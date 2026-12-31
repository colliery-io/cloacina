/*
 *  Copyright 2025-2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The merge of the saved contexts of the dependencies of a task, and the
//! record that makes it possible (CLOACINA-T-1723).
//!
//! Two dependencies can hold two values of one key. A saved context does not
//! tell which task changed the key. So each completed task also saves a
//! record of its changes, [`Changes`]: paths and task ids, never a value.
//!
//! The *writer* of a value is the task that changed it last. A task has *seen*
//! a change when the writer is the task itself, or when a chain of
//! dependencies leads back to the writer. A value replaces the value of a
//! different dependency when its task has seen that change, and the other task
//! has not seen this change. When neither or each has seen the other, the
//! dependency listed last wins, objects merge key by key, and arrays join.
//!
//! The merge reads the records of the run only when two dependencies differ in
//! a value or in a removed key. When a record is missing, damaged or of a
//! different version, the merge does not look at who changed a value.
//!
//! This module does no I/O. [`super::context_builder`] reads and writes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use cloacina_workflow::TASK_ATTEMPT_KEY;
use cloacina_workflow::secret::SECRET_REFS_KEY;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::Context;
use crate::dal::unified::task_execution_metadata::SavedOutput;
use crate::database::universal_types::UniversalUuid;

/// The name of the record in `task_executions.task_configuration`.
const RECORD: &str = "context_writes";

/// The version of the record that this module writes and reads.
const RECORD_VERSION: u64 = 1;

/// Two floats this number of steps apart are one value: an agent or a package
/// of 0.15 or earlier can move a float by one step each time that it reads it.
const FLOAT_STEPS: u64 = 4;

/// The stand-in for a writer that is no task: the first context of the run.
const FIRST_CONTEXT: usize = usize::MAX;

/// The changes that one task made to its context, as JSON pointers (RFC 6901).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Changes {
    version: u64,
    /// The saved context that this record is about. A record of an earlier
    /// attempt names a different context, and does not count.
    context_id: Option<String>,
    /// The dependencies that had a saved context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parents: Vec<String>,
    /// The paths that the task added or changed. Also the paths of the arrays
    /// that the merge for this task joined.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    wrote: BTreeSet<String>,
    /// The paths that the task got and did not return, with no call that
    /// removed them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    dropped: BTreeSet<String>,
    /// The writer of each path for which the merge had to select one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    merged: BTreeMap<String, String>,
    /// The keys that a task removed and that are still absent, with that task.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    removed: BTreeMap<String, String>,
}

impl Changes {
    /// The record in `task_configuration`, if it is one that this version can
    /// read and it is about the saved context `context_id`.
    fn read(task_configuration: &str, context_id: Option<UniversalUuid>) -> Option<Self> {
        let mut configuration: Value = serde_json::from_str(task_configuration).ok()?;
        let record = configuration.get_mut(RECORD)?.take();
        if record.get("version")?.as_u64()? != RECORD_VERSION {
            return None;
        }
        let changes: Changes = serde_json::from_value(record).ok()?;
        (changes.context_id == context_id.map(|id| id.to_string())).then_some(changes)
    }

    /// What this record says about the writer of `path`. `None`: the task
    /// passed the value on, and its dependencies know.
    fn writer(&self, task: usize, path: &str, index: &HashMap<String, usize>) -> Option<Writer> {
        let mut prefixes = std::iter::successors(Some(path), |p| {
            let cut = p.rfind('/')?;
            (cut > 0).then(|| &p[..cut])
        });
        // A removed key is a path of one part.
        let key = path[1..].split('/').next().unwrap_or_default();
        if prefixes.clone().any(|p| self.dropped.contains(p))
            || self.removed.contains_key(&unescape(key))
        {
            return Some(None);
        }
        if prefixes.any(|p| self.wrote.contains(p)) {
            return Some(Some(task));
        }
        self.merged
            .get(path)
            .map(|name| Some(index.get(name).copied().unwrap_or(FIRST_CONTEXT)))
    }
}

/// The task that changed a value last. `None` when the task that was asked
/// does not have the value.
type Writer = Option<usize>;

/// The saved output of one dependency.
pub(super) struct Parent {
    /// The task id of the dependency.
    pub(super) task: String,
    pub(super) context: HashMap<String, Value>,
    /// The keys that are absent because a task removed them, with that task.
    removed: BTreeMap<String, String>,
}

impl Parent {
    pub(super) fn new(
        task: String,
        context: HashMap<String, Value>,
        task_configuration: &str,
        context_id: Option<UniversalUuid>,
    ) -> Self {
        let removed = Changes::read(task_configuration, context_id)
            .map(|changes| changes.removed)
            .unwrap_or_default();
        Self {
            task,
            context,
            removed,
        }
    }
}

/// The records of the dependencies of a task and of all tasks before them.
pub(super) struct Lineage {
    names: Vec<String>,
    index: HashMap<String, usize>,
    records: Vec<Changes>,
    parents: Vec<Vec<usize>>,
    /// For each task, a bit set of the tasks whose changes it has seen.
    seen: Vec<Vec<u64>>,
}

impl Lineage {
    /// Reads the records of `tasks` and of all tasks before them. `Err` names
    /// a task whose record is missing, damaged or of a different version.
    pub(super) fn read(
        saved: &HashMap<String, SavedOutput>,
        tasks: &[Parent],
    ) -> Result<Self, String> {
        let mut names = Vec::new();
        let mut index = HashMap::new();
        let mut records: Vec<Changes> = Vec::new();
        let mut open: Vec<String> = tasks.iter().map(|p| p.task.clone()).collect();
        while let Some(task) = open.pop() {
            if index.contains_key(&task) {
                continue;
            }
            let Some(changes) = saved
                .get(&task)
                .and_then(|s| Changes::read(&s.task_configuration, s.context_id))
            else {
                return Err(task);
            };
            open.extend(changes.parents.iter().cloned());
            names.push(task.clone());
            index.insert(task, records.len());
            records.push(changes);
        }
        let parents: Vec<Vec<usize>> = records
            .iter()
            .map(|r| r.parents.iter().map(|p| index[p]).collect())
            .collect();

        // Each task after its dependencies. A damaged record can make a loop.
        let mut waits: Vec<usize> = parents.iter().map(Vec::len).collect();
        let mut children = vec![Vec::new(); records.len()];
        for (task, parents) in parents.iter().enumerate() {
            for parent in parents {
                children[*parent].push(task);
            }
        }
        let mut ready: Vec<usize> = (0..waits.len()).filter(|t| waits[*t] == 0).collect();
        let mut seen = vec![Vec::new(); records.len()];
        while let Some(task) = ready.pop() {
            let mut set = vec![0u64; records.len().div_ceil(64)];
            set[task / 64] |= 1 << (task % 64);
            for parent in &parents[task] {
                for (all, one) in set.iter_mut().zip(&seen[*parent]) {
                    *all |= *one;
                }
            }
            seen[task] = set;
            for child in &children[task] {
                waits[*child] -= 1;
                if waits[*child] == 0 {
                    ready.push(*child);
                }
            }
        }
        if let Some(task) = seen.iter().position(Vec::is_empty) {
            return Err(names.swap_remove(task));
        }
        Ok(Self {
            names,
            index,
            records,
            parents,
            seen,
        })
    }

    fn has_seen(&self, task: usize, writer: usize) -> bool {
        writer == FIRST_CONTEXT || self.seen[task][writer / 64] & (1 << (writer % 64)) != 0
    }

    /// Of the versions that the tasks `versions` hold, with their writers: the
    /// positions of those that no other version replaces.
    fn newest(&self, versions: &[(usize, Vec<usize>)]) -> Vec<usize> {
        let seen_all = |task: usize, writers: &[usize]| {
            writers.iter().all(|writer| self.has_seen(task, *writer))
        };
        let newest: Vec<usize> = (0..versions.len())
            .filter(|i| {
                let (task, writers) = &versions[*i];
                !versions.iter().any(|(other, other_writers)| {
                    seen_all(*other, writers) && !seen_all(*task, other_writers)
                })
            })
            .collect();
        if newest.is_empty() {
            (0..versions.len()).collect()
        } else {
            newest
        }
    }

    /// The writer of the value that `task` holds at `path`.
    fn writer(&self, task: usize, path: &str) -> Writer {
        // One pass with no recursion: a chain of tasks can be long.
        let mut known: HashMap<usize, Writer> = HashMap::new();
        let mut open = vec![task];
        while let Some(&task) = open.last() {
            if known.contains_key(&task) {
                open.pop();
                continue;
            }
            let writer = match self.records[task].writer(task, path, &self.index) {
                Some(writer) => writer,
                None if self.parents[task].is_empty() => Some(FIRST_CONTEXT),
                None => {
                    let before = open.len();
                    open.extend(self.parents[task].iter().filter(|p| !known.contains_key(p)));
                    if open.len() > before {
                        continue;
                    }
                    let versions: Vec<(usize, Vec<usize>)> = self.parents[task]
                        .iter()
                        .filter_map(|p| Some((*p, vec![known[p]?])))
                        .collect();
                    self.newest(&versions).last().map(|i| versions[*i].1[0])
                }
            };
            known.insert(task, writer);
            open.pop();
        }
        known[&task]
    }

    /// The writers of `value`, which `task` holds at `path`: one for each part
    /// of an object.
    fn writers(&self, task: usize, path: &str, value: &Value) -> Vec<usize> {
        let mut writers: Vec<usize> = leaves(path, value)
            .iter()
            .map(|leaf| self.writer(task, leaf).unwrap_or(FIRST_CONTEXT))
            .collect();
        writers.sort_unstable();
        writers.dedup();
        writers
    }
}

/// The context that a task gets, and what its record needs to know about it.
#[derive(Debug, Clone, Default)]
pub struct TaskInput {
    parents: Vec<String>,
    pub(super) context: HashMap<String, Value>,
    joined: BTreeSet<String>,
    merged: BTreeMap<String, String>,
    removed: BTreeMap<String, String>,
}

impl TaskInput {
    /// The input of a task with no dependencies.
    pub(super) fn first(context: HashMap<String, Value>) -> Self {
        Self {
            context,
            ..Self::default()
        }
    }

    /// The merged context, for a caller that saves no record.
    pub(crate) fn into_context(self) -> Context<Value> {
        Context::from_data(self.context)
    }

    /// Merges the saved outputs of `parents`, in the order that the task
    /// declares them. With no `lineage`, the merge does not look at who
    /// changed a value.
    pub(super) fn merge(parents: &[Parent], lineage: Option<&Lineage>) -> Self {
        let mut input = Self {
            parents: parents.iter().map(|p| p.task.clone()).collect(),
            ..Self::default()
        };
        for key in keys_of(parents) {
            let versions: Vec<(&Parent, &Value)> = parents
                .iter()
                .filter_map(|p| p.context.get(key).map(|v| (p, v)))
                .collect();
            let removals: Vec<&String> =
                parents.iter().filter_map(|p| p.removed.get(key)).collect();
            let lineage = lineage.filter(|_| !of_the_engine(key));
            let path = pointer("", key);
            let value = match lineage {
                Some(lineage) if !removals.is_empty() => {
                    let stay = match settle_removal(lineage, key, &path, parents) {
                        Ok(stay) => stay,
                        Err(remover) => {
                            input.removed.insert(key.clone(), remover.clone());
                            continue;
                        }
                    };
                    let value = input.merge_values(Some(lineage), &path, &stay);
                    input.record_writers(lineage, &path, &value, &stay);
                    value
                }
                _ if versions.is_empty() => {
                    if let Some(remover) = removals.last() {
                        input.removed.insert(key.clone(), (*remover).clone());
                    }
                    continue;
                }
                _ => input.merge_values(lineage, &path, &versions),
            };
            input.context.insert(key.clone(), value);
        }
        input
    }

    /// Merges the values that dependencies hold at `path`.
    fn merge_values(
        &mut self,
        lineage: Option<&Lineage>,
        path: &str,
        versions: &[(&Parent, &Value)],
    ) -> Value {
        let (_, last) = versions[versions.len() - 1];
        if versions.iter().all(|(_, value)| same(value, last)) {
            return last.clone();
        }
        if versions.iter().all(|(_, value)| value.is_object()) {
            let mut merged = serde_json::Map::new();
            for (_, value) in versions {
                for key in value.as_object().into_iter().flat_map(|o| o.keys()) {
                    if merged.contains_key(key) {
                        continue;
                    }
                    let parts: Vec<(&Parent, &Value)> = versions
                        .iter()
                        .filter_map(|(p, v)| v.get(key).map(|part| (*p, part)))
                        .collect();
                    let value = self.merge_values(lineage, &pointer(path, key), &parts);
                    merged.insert(key.clone(), value);
                }
            }
            return Value::Object(merged);
        }

        // The dependencies differ here. First take out the values that a
        // different one replaces.
        let mut stay: Vec<(&Parent, &Value)> = match lineage {
            Some(lineage) => {
                let writers: Vec<(usize, Vec<usize>)> = versions
                    .iter()
                    .map(|(p, value)| {
                        let task = lineage.index[&p.task];
                        (task, lineage.writers(task, path, value))
                    })
                    .collect();
                let newest = lineage.newest(&writers);
                newest.into_iter().map(|i| versions[i]).collect()
            }
            None => versions.to_vec(),
        };
        // Then the one listed last wins, with those of its type before it.
        let (_, last) = stay[stay.len() - 1];
        let same_type = |value: &Value| {
            (value.is_object() && last.is_object()) || (value.is_array() && last.is_array())
        };
        let from = stay
            .iter()
            .rposition(|(_, value)| !same_type(value))
            .map_or(0, |at| (at + 1).min(stay.len() - 1));
        stay.drain(..from);

        let equal = stay.iter().all(|(_, value)| same(value, last));
        let value = if last.is_array() && !equal {
            self.joined.insert(path.to_string());
            return join(stay.iter().map(|(_, value)| *value));
        } else if last.is_object() && !equal {
            self.merge_values(lineage, path, &stay)
        } else {
            last.clone()
        };
        if let Some(lineage) = lineage {
            self.record_writers(lineage, path, &value, &stay);
        }
        value
    }

    /// Records who wrote each part of `value`, which the merge took from the
    /// dependencies `from`. A part that has a record keeps it.
    fn record_writers(
        &mut self,
        lineage: &Lineage,
        path: &str,
        value: &Value,
        from: &[(&Parent, &Value)],
    ) {
        for leaf in leaves(path, value) {
            if self.merged.contains_key(&leaf) || self.joined.contains(&leaf) {
                continue;
            }
            let versions: Vec<(usize, Vec<usize>)> = from
                .iter()
                .map(|(p, _)| lineage.index[&p.task])
                .filter_map(|task| Some((task, vec![lineage.writer(task, &leaf)?])))
                .collect();
            let writer = lineage.newest(&versions).last().map(|i| versions[*i].1[0]);
            if let Some(name) = writer.map(|w| lineage.names.get(w).cloned().unwrap_or_default()) {
                self.merged.insert(leaf, name);
            }
        }
    }

    /// The record of the changes that the task `task` made to this input to
    /// get `output`.
    pub(super) fn changes(self, task: &str, output: &Context<Value>) -> TaskChanges {
        let mut changes = Changes {
            version: RECORD_VERSION,
            parents: self.parents,
            wrote: self.joined,
            merged: self.merged,
            removed: self.removed,
            ..Changes::default()
        };
        changes.removed.retain(|key, _| output.get(key).is_none());
        for (key, value) in output.data() {
            if !of_the_engine(key) {
                let path = pointer("", key);
                match self.context.get(key) {
                    Some(before) => compare(&path, before, value, &mut changes),
                    None => _ = changes.wrote.insert(path),
                }
            }
        }
        let by_call: HashSet<&str> = output.removed_keys().collect();
        for key in self.context.keys() {
            if of_the_engine(key) || output.get(key).is_some() {
                continue;
            }
            if by_call.contains(key.as_str()) {
                changes.removed.insert(key.clone(), task.to_string());
            } else {
                changes.dropped.insert(pointer("", key));
            }
        }
        TaskChanges(changes)
    }
}

/// The record of one task, before its context has an id.
#[derive(Clone)]
pub(super) struct TaskChanges(Changes);

impl TaskChanges {
    /// The record as the member of `task_configuration` that holds it.
    pub(super) fn of_context(mut self, context_id: Option<UniversalUuid>) -> (&'static str, Value) {
        self.0.context_id = context_id.map(|id| id.to_string());
        // A map of strings always becomes JSON.
        (RECORD, serde_json::to_value(self.0).unwrap_or_default())
    }
}

/// Selects between the values of `key` and its removals. Gives the values that
/// stay, or as the error the task that removed the key, when it stays removed.
fn settle_removal<'a>(
    lineage: &Lineage,
    key: &str,
    path: &str,
    parents: &'a [Parent],
) -> Result<Vec<(&'a Parent, &'a Value)>, &'a String> {
    // Each dependency that has the key or knows of its removal.
    let versions: Vec<(&Parent, Result<&Value, &String>)> = parents
        .iter()
        .filter_map(|p| {
            let value = p.context.get(key).map(Ok);
            Some((p, value.or_else(|| p.removed.get(key).map(Err))?))
        })
        .collect();
    let writers: Vec<(usize, Vec<usize>)> = versions
        .iter()
        .map(|(p, version)| {
            let task = lineage.index[&p.task];
            let writers = match version {
                Ok(value) => lineage.writers(task, path, value),
                Err(remover) => vec![
                    lineage
                        .index
                        .get(*remover)
                        .copied()
                        .unwrap_or(FIRST_CONTEXT),
                ],
            };
            (task, writers)
        })
        .collect();
    // The one listed last wins, with the values before it up to a removal.
    let mut stay = Vec::new();
    for i in lineage.newest(&writers).into_iter().rev() {
        match versions[i] {
            (parent, Ok(value)) => stay.push((parent, value)),
            (_, Err(remover)) if stay.is_empty() => return Err(remover),
            _ => break,
        }
    }
    stay.reverse();
    Ok(stay)
}

/// Tells if `parents` differ in a value or in a removed key, so that the merge
/// must know who changed what.
pub(super) fn differ(parents: &[Parent]) -> bool {
    parents.len() > 1
        && keys_of(parents).any(|key| {
            let values: Vec<&Value> =
                parents.iter().filter_map(|p| p.context.get(key)).collect();
            let mut removals = parents.iter().filter_map(|p| p.removed.get(key));
            let removal = removals.next();
            if values.is_empty() {
                return removals.any(|task| Some(task) != removal);
            }
            !of_the_engine(key) && (removal.is_some() || conflict(&values))
        })
}

/// Tells if the values at one path need a decision. Objects do not when no key
/// that they share needs one.
fn conflict(values: &[&Value]) -> bool {
    let objects: Vec<_> = values.iter().filter_map(|v| v.as_object()).collect();
    if objects.len() < values.len() {
        return values[1..].iter().any(|v| !same(values[0], v));
    }
    let mut before = HashSet::new();
    objects
        .iter()
        .flat_map(|o| o.keys())
        .filter(|key| before.insert(*key))
        .any(|key| {
            let parts: Vec<&Value> = objects.iter().filter_map(|o| o.get(key)).collect();
            conflict(&parts)
        })
}

/// Each key that a dependency holds or knows as removed, one time.
fn keys_of(parents: &[Parent]) -> impl Iterator<Item = &String> {
    let mut before = HashSet::new();
    parents
        .iter()
        .flat_map(|p| p.context.keys().chain(p.removed.keys()))
        .filter(move |key| before.insert(*key))
}

/// The keys that the engine writes again for each task. No task changes them.
fn of_the_engine(key: &str) -> bool {
    key == SECRET_REFS_KEY || key == TASK_ATTEMPT_KEY
}

/// Merges two values with no knowledge of who changed them.
pub(super) fn merge_two(existing: &Value, new: &Value) -> Value {
    let of = |value: &Value| Parent {
        task: String::new(),
        context: HashMap::from([(String::new(), value.clone())]),
        removed: BTreeMap::new(),
    };
    let mut merged = TaskInput::merge(&[of(existing), of(new)], None);
    merged.context.remove("").unwrap_or_default()
}

/// The elements of all arrays, in order, each one time. The first array keeps
/// its own duplicates.
fn join<'a>(mut arrays: impl Iterator<Item = &'a Value>) -> Value {
    let mut all = arrays
        .next()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in arrays.filter_map(Value::as_array).flatten() {
        if !all.iter().any(|have| same(have, item)) {
            all.push(item.clone());
        }
    }
    Value::Array(all)
}

/// Records at `path` what changed from `before` to `after`.
fn compare(path: &str, before: &Value, after: &Value, changes: &mut Changes) {
    let (Value::Object(old), Value::Object(new)) = (before, after) else {
        if !same(before, after) {
            changes.wrote.insert(path.to_string());
        }
        return;
    };
    for (key, value) in new {
        let path = pointer(path, key);
        match old.get(key) {
            Some(before) => compare(&path, before, value, changes),
            None => _ = changes.wrote.insert(path),
        }
    }
    for key in old.keys().filter(|key| !new.contains_key(*key)) {
        changes.dropped.insert(pointer(path, key));
    }
}

/// Tells if two values are equal. Floats a few steps apart in the last place
/// are equal ([`FLOAT_STEPS`]).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) if a.is_f64() && b.is_f64() => {
            let steps = |n: &serde_json::Number| {
                let bits = n.as_f64().unwrap_or_default().to_bits() as i64;
                // An order of the floats with no gap at zero.
                if bits < 0 { i64::MIN - bits } else { bits }
            };
            steps(a).abs_diff(steps(b)) <= FLOAT_STEPS
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        _ => a == b,
    }
}

/// The paths of the parts of `value` that are not objects. An empty object is
/// a part too.
fn leaves(path: &str, value: &Value) -> Vec<String> {
    match value {
        Value::Object(object) if !object.is_empty() => object
            .iter()
            .flat_map(|(key, value)| leaves(&pointer(path, key), value))
            .collect(),
        _ => vec![path.to_string()],
    }
}

/// The JSON pointer of `key` below `path`.
fn pointer(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// The key of one part of a JSON pointer.
fn unescape(part: &str) -> String {
    part.replace("~1", "/").replace("~0", "~")
}

#[cfg(test)]
#[path = "context_merge/tests.rs"]
mod tests;
