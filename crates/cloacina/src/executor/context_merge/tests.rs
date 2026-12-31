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

//! The merge and the record (CLOACINA-T-1723), with no database. [`Run`] runs
//! the tasks of a workflow as the executors do: merge, body, save.

use super::*;
use serde_json::json;

/// A run: its first context, and what each task saved.
struct Run {
    first: Value,
    saved: HashMap<String, SavedOutput>,
    contexts: HashMap<String, HashMap<String, Value>>,
}

impl Run {
    fn new(first: Value) -> Self {
        Self {
            first,
            saved: HashMap::new(),
            contexts: HashMap::new(),
        }
    }

    /// The saved outputs of `dependencies`, without a dependency that has no
    /// saved context, as in the database.
    fn parents(&self, dependencies: &[&str]) -> Vec<Parent> {
        dependencies
            .iter()
            .filter_map(|task| {
                let saved = self.saved.get(*task)?;
                Some(Parent::new(
                    task.to_string(),
                    self.contexts[*task].clone(),
                    &saved.task_configuration,
                    saved.context_id,
                ))
            })
            .collect()
    }

    fn input(&self, dependencies: &[&str]) -> TaskInput {
        if dependencies.is_empty() {
            return TaskInput::first(serde_json::from_value(self.first.clone()).unwrap());
        }
        let parents = self.parents(dependencies);
        let lineage = differ(&parents)
            .then(|| Lineage::read(&self.saved, &parents).ok())
            .flatten();
        TaskInput::merge(&parents, lineage.as_ref())
    }

    /// Runs `task` with `body`, and gives the input that it got.
    fn task(
        &mut self,
        task: &str,
        dependencies: &[&str],
        body: impl FnOnce(&mut Context<Value>),
    ) -> Value {
        let input = self.input(dependencies);
        let got = json!(input.context);
        let mut context = Context::from_data(input.context.clone());
        body(&mut context);
        let changes = input.changes(task, &context);
        let id = (!context.data().is_empty()).then(UniversalUuid::new_v4);
        let (name, value) = changes.of_context(id);
        self.save(task, id, json!({"kept": 1, name: value}), context);
        got
    }

    fn save(
        &mut self,
        task: &str,
        context_id: Option<UniversalUuid>,
        configuration: Value,
        context: Context<Value>,
    ) {
        self.saved.insert(
            task.to_string(),
            SavedOutput {
                task_name: task.to_string(),
                context_id,
                task_configuration: configuration.to_string(),
            },
        );
        self.contexts.insert(task.to_string(), context.into_data());
    }

    /// The size of the record of `task`, in bytes.
    fn record_size(&self, task: &str) -> usize {
        self.saved[task].task_configuration.len()
    }
}

/// A body that passes its input on.
fn pass(_: &mut Context<Value>) {}

/// A body that sets `key`.
fn set(key: &str, value: Value) -> impl FnOnce(&mut Context<Value>) {
    move |context| context.insert_as(key, value).unwrap()
}

/// A body that removes `key` with the context API.
fn remove(key: &str) -> impl FnOnce(&mut Context<Value>) {
    move |context| _ = context.remove(key)
}

/// A body that returns a new context with only `value`.
fn return_only(value: Value) -> impl FnOnce(&mut Context<Value>) {
    move |context| *context = Context::from_data(serde_json::from_value(value).unwrap())
}

/// Two dependencies of `last`, in the two orders that it can declare them.
const ORDERS: [[&str; 2]; 2] = [["b", "c"], ["c", "b"]];

#[test]
fn a_change_wins_over_a_task_that_only_passed_the_key_on() {
    let mut run = Run::new(json!({}));
    run.task("split", &[], set("status", json!("new")));
    run.task("b", &["split"], set("status", json!("done")));
    run.task("c", &["split"], pass);
    for order in ORDERS {
        assert_eq!(run.input(&order).context["status"], "done", "{order:?}");
    }
}

#[test]
fn a_change_wins_from_a_longer_branch() {
    let mut run = Run::new(json!({"status": "new"}));
    run.task("split", &[], pass);
    run.task("b1", &["split"], set("status", json!("done")));
    run.task("b", &["b1"], pass);
    run.task("c1", &["split"], pass);
    run.task("c", &["c1"], pass);
    for order in ORDERS {
        assert_eq!(run.input(&order).context["status"], "done", "{order:?}");
    }
}

/// `b` and `c` come from `split`. Two later tasks hold the same two outputs in
/// both runs, and only the history tells which value is newer.
#[test]
fn equal_outputs_with_a_different_history_give_a_different_result() {
    let first = |run: &mut Run| {
        run.task("split", &[], set("status", json!("new")));
        run.task("b", &["split"], set("status", json!("done")));
        run.task("c", &["split"], pass);
    };
    // `f` passes on what `c` never changed.
    let mut run = Run::new(json!({}));
    first(&mut run);
    run.task("e", &["b"], pass);
    run.task("f", &["c"], pass);
    assert_eq!(run.input(&["e", "f"]).context["status"], "done");

    // `f` read `done` and set the status back.
    let mut run = Run::new(json!({}));
    first(&mut run);
    run.task("e", &["b"], pass);
    let got = run.task("f", &["b", "c"], set("status", json!("new")));
    assert_eq!(got["status"], "done");
    assert_eq!(run.input(&["e", "f"]).context["status"], "new");
    assert_eq!(run.input(&["f", "e"]).context["status"], "new");
}

#[test]
fn with_two_changes_the_dependency_listed_last_wins() {
    let mut run = Run::new(json!({"status": "new"}));
    run.task("split", &[], pass);
    run.task("b", &["split"], set("status", json!("b")));
    run.task("c", &["split"], set("status", json!("c")));
    run.task("d", &["split"], pass);
    assert_eq!(run.input(&["b", "c", "d"]).context["status"], "c");
    assert_eq!(run.input(&["d", "c", "b"]).context["status"], "b");
}

#[test]
fn a_key_set_to_the_value_that_it_has_is_no_change() {
    let mut run = Run::new(json!({"status": "new"}));
    run.task("split", &[], pass);
    run.task("b", &["split"], set("status", json!("done")));
    run.task("c", &["split"], set("status", json!("new")));
    for order in ORDERS {
        assert_eq!(run.input(&order).context["status"], "done", "{order:?}");
    }
}

#[test]
fn a_key_removed_with_the_api_stays_removed_and_a_missing_key_does_not() {
    let mut run = Run::new(json!({"draft": 1, "id": 7}));
    run.task("split", &[], pass);
    run.task("b", &["split"], remove("draft"));
    run.task("b2", &["b"], pass);
    run.task("c", &["split"], pass);
    run.task("new", &["split"], return_only(json!({"rows": 3})));
    run.task("late", &["b2"], set("draft", json!(2)));

    // The task and a task after it.
    for removed in ["b", "b2"] {
        assert_eq!(json!(run.input(&[removed, "c"]).context), json!({"id": 7}));
        assert_eq!(json!(run.input(&["c", removed]).context), json!({"id": 7}));
    }
    // A new context with only its own keys removes nothing.
    for order in [["new", "c"], ["c", "new"]] {
        assert_eq!(
            json!(run.input(&order).context),
            json!({"draft": 1, "id": 7, "rows": 3})
        );
    }
    // Set again after the removal.
    for order in [["late", "c"], ["late", "b"], ["b", "late"]] {
        assert_eq!(run.input(&order).context["draft"], 2, "{order:?}");
    }
    // Removed in one branch and changed in the other: the one listed last.
    run.task("change", &["split"], set("draft", json!(9)));
    assert_eq!(run.input(&["b", "change"]).context["draft"], 9);
    assert!(!run.input(&["change", "b"]).context.contains_key("draft"));
}

/// The merge knows the removal also when no dependency holds the key any more,
/// and after the merge that settled it.
#[test]
fn a_removal_goes_through_a_merge() {
    let mut run = Run::new(json!({"draft": 1, "id": 7}));
    run.task("split", &[], pass);
    run.task("b", &["split"], remove("draft"));
    run.task("c", &["split"], pass);
    run.task("merged", &["b", "c"], pass);
    assert_eq!(run.input(&["merged", "c"]).context.len(), 1);
    assert_eq!(run.input(&["c", "merged"]).context.len(), 1);
}

#[test]
fn objects_merge_key_by_key_with_the_same_rule() {
    let mut run = Run::new(json!({"order": {"status": "new", "rows": 0, "note": "x"}}));
    run.task("split", &[], pass);
    run.task(
        "b",
        &["split"],
        set("order", json!({"status": "done", "rows": 0, "note": "x"})),
    );
    // Adds a part, and does not return `note`.
    run.task(
        "c",
        &["split"],
        set("order", json!({"status": "new", "rows": 5, "by/who": "c"})),
    );
    for order in ORDERS {
        assert_eq!(
            run.input(&order).context["order"],
            json!({"status": "done", "rows": 5, "note": "x", "by/who": "c"}),
            "{order:?}"
        );
    }
}

#[test]
fn a_newer_array_replaces_and_independent_arrays_join() {
    let mut run = Run::new(json!({"tags": ["a", "b"]}));
    run.task("split", &[], pass);
    run.task("b", &["split"], set("tags", json!(["a"])));
    run.task("c", &["split"], pass);
    for order in ORDERS {
        assert_eq!(run.input(&order).context["tags"], json!(["a"]), "{order:?}");
    }
    // Two changes join. The joined array is newer than each part of it.
    run.task("d", &["split"], set("tags", json!(["d"])));
    let got = run.task("joined", &["b", "d"], pass);
    assert_eq!(got["tags"], json!(["a", "d"]));
    run.task("b2", &["b"], pass);
    assert_eq!(
        run.input(&["joined", "b2"]).context["tags"],
        json!(["a", "d"])
    );
    assert_eq!(
        run.input(&["b2", "joined"]).context["tags"],
        json!(["a", "d"])
    );
}

#[test]
fn values_of_different_types_follow_the_same_rule() {
    let mut run = Run::new(json!({"x": 1}));
    run.task("split", &[], pass);
    run.task("b", &["split"], set("x", json!({"a": 1, "deep": {"b": 2}})));
    run.task("c", &["split"], pass);
    for order in ORDERS {
        let got = run.input(&order);
        assert_eq!(got.context["x"], json!({"a": 1, "deep": {"b": 2}}));
    }
    // Two changes with different types: the one listed last, and a later
    // change of a part of it wins.
    run.task("d", &["split"], set("x", json!("text")));
    assert_eq!(run.input(&["b", "d"]).context["x"], "text");
    let got = run.task("m", &["d", "b"], pass);
    assert_eq!(got["x"]["a"], 1);
    run.task("b2", &["b"], set("x", json!({"a": 5, "deep": {"b": 2}})));
    assert_eq!(run.input(&["b2", "m"]).context["x"]["a"], 5);
    assert_eq!(run.input(&["m", "b2"]).context["x"]["a"], 5);
}

#[test]
fn a_dependency_with_no_saved_context_adds_nothing_and_hides_what_is_before_it() {
    let mut run = Run::new(json!({"status": "new"}));
    run.task("split", &[], pass);
    run.task("b", &["split"], set("status", json!("done")));
    // `failed` depends on `b` and saved nothing. `after` got nothing from it.
    run.task("after", &["failed"], set("status", json!("after")));
    assert_eq!(run.input(&["failed", "b"]).context["status"], "done");
    // `after` has not seen `done`: the one listed last wins.
    assert_eq!(run.input(&["after", "b"]).context["status"], "done");
    assert_eq!(run.input(&["b", "after"]).context["status"], "after");
}

#[test]
fn a_float_that_moved_in_its_last_place_is_no_change() {
    let moved = f64::from_bits(0.1f64.to_bits() + 3);
    let far = f64::from_bits(0.1f64.to_bits() + 5);
    assert!(same(&json!(0.1), &json!(moved)));
    assert!(!same(&json!(0.1), &json!(far)));
    assert!(same(&json!(0.0), &json!(-0.0)));
    assert!(!same(&json!(1), &json!(1.0)));
    assert!(!same(&json!(-0.1), &json!(0.1)));
    assert!(same(&json!([{"a": 0.1}]), &json!([{"a": moved}])));

    let mut run = Run::new(json!({"rate": 0.1}));
    run.task("split", &[], pass);
    run.task("b", &["split"], set("rate", json!(0.5)));
    run.task("c", &["split"], set("rate", json!(moved)));
    for order in ORDERS {
        assert_eq!(run.input(&order).context["rate"], 0.5, "{order:?}");
    }
}

#[test]
fn the_keys_of_the_engine_have_no_record() {
    let mut run = Run::new(json!({SECRET_REFS_KEY: {"a": "b"}, "x": 1}));
    run.task("split", &[], pass);
    run.task("b", &["split"], return_only(json!({"x": 2})));
    run.task("c", &["split"], set(TASK_ATTEMPT_KEY, json!(3)));
    assert!(!run.saved["b"].task_configuration.contains(SECRET_REFS_KEY));
    assert!(!run.saved["c"].task_configuration.contains(TASK_ATTEMPT_KEY));
    assert_eq!(run.input(&["b", "c"]).context["x"], 2);
}

/// A record that this version cannot read never fails a run. The dependency
/// listed last wins, as before CLOACINA-T-1723.
#[test]
fn an_unusable_record_gives_the_rule_without_records() {
    let damage: [fn(&mut Value); 7] = [
        |c| *c = json!({}),
        |c| *c = json!("text"),
        |c| c[RECORD] = json!(null),
        |c| c[RECORD]["version"] = json!(2),
        |c| c[RECORD]["wrote"] = json!(5),
        |c| c[RECORD]["context_id"] = json!(UniversalUuid::new_v4().to_string()),
        // A loop, and a task with no record.
        |c| c[RECORD]["parents"] = json!(["b"]),
    ];
    for (n, damage) in damage.iter().enumerate() {
        let mut run = Run::new(json!({"status": "new"}));
        run.task("split", &[], pass);
        run.task("b", &["split"], set("status", json!("done")));
        run.task("c", &["split"], pass);
        let saved = run.saved.get_mut("b").unwrap();
        let mut configuration: Value = serde_json::from_str(&saved.task_configuration).unwrap();
        damage(&mut configuration);
        saved.task_configuration = configuration.to_string();
        assert_eq!(run.input(&["b", "c"]).context["status"], "new", "case {n}");
        assert_eq!(run.input(&["c", "b"]).context["status"], "done", "case {n}");
    }
}

#[test]
fn a_long_chain_needs_no_deep_stack() {
    let mut run = Run::new(json!({"status": "new"}));
    run.task("b0", &[], pass);
    run.task("c", &["b0"], pass);
    run.task("b1", &["b0"], set("status", json!("done")));
    for n in 1..5_000 {
        run.task(&format!("b{}", n + 1), &[&format!("b{n}")], pass);
    }
    assert_eq!(run.input(&["b5000", "c"]).context["status"], "done");
}

/// The record holds paths and names, so its size follows the count of the
/// changed keys and not the count of the keys.
#[test]
fn the_size_of_a_record_follows_the_changes() {
    let keys: serde_json::Map<String, Value> = (0..10_000)
        .map(|n| (format!("key-number-{n:09}"), json!(n)))
        .collect();
    let mut run = Run::new(Value::Object(keys.clone()));
    run.task("pass", &[], pass);
    run.task("one", &["pass"], set("key-number-000000001", json!("x")));
    assert!(run.record_size("pass") < 150, "{}", run.record_size("pass"));
    assert!(run.record_size("one") < 200, "{}", run.record_size("one"));
    let mut run = Run::new(json!({}));
    run.task("all", &[], return_only(Value::Object(keys)));
    assert!(
        run.record_size("all") < 250_000,
        "{}",
        run.record_size("all")
    );
}

// ── Random graphs ───────────────────────────────────────────────────

/// A small generator (xorshift), so that each run of the test has the same
/// graphs.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// What the model knows about one path of the output of a task: its value and
/// its writer, or the task that removed it. `None`: the path is not there.
type Cell = Option<(Option<Value>, usize)>;

const PATHS: [&str; 5] = ["/s", "/t", "/o/a", "/o/b", "/o/t"];

/// The rule in the plain form: the model carries the writer with each value, so
/// it needs no record. `task` is the task that merges.
fn model_merge(cells: &[(usize, Cell)], seen: &[HashSet<usize>], task: usize) -> Cell {
    let versions: Vec<(usize, Option<Value>, usize)> = cells
        .iter()
        .filter_map(|(parent, cell)| {
            let (value, writer) = cell.clone()?;
            Some((*parent, value, writer))
        })
        .collect();
    let newest: Vec<_> = versions
        .iter()
        .filter(|(parent, _, writer)| {
            !versions.iter().any(|(other, _, newer)| {
                seen[*other].contains(writer) && !seen[*parent].contains(newer)
            })
        })
        .collect();
    let newest: Vec<_> = if newest.is_empty() {
        versions.iter().collect()
    } else {
        newest
    };
    let (_, last, writer) = newest.last()?;
    let mut arrays: Vec<&Value> = newest
        .iter()
        .rev()
        .map_while(|(_, value, _)| value.as_ref().filter(|v| v.is_array()))
        .collect();
    arrays.reverse();
    // Arrays that all dependencies hold in the same form do not join.
    if arrays.iter().any(|array| *array != arrays[0]) {
        let mut all: Vec<Value> = Vec::new();
        for item in arrays.iter().flat_map(|a| a.as_array().unwrap()) {
            if !all.contains(item) {
                all.push(item.clone());
            }
        }
        return Some((Some(Value::Array(all)), task));
    }
    Some((last.clone(), *writer))
}

/// The merge of 0.15.0, for the runs with a task that saved no record.
fn merge_of_0_15(existing: &Value, new: &Value) -> Value {
    match (existing, new) {
        (Value::Array(existing), Value::Array(new)) => {
            let mut merged = existing.clone();
            for item in new {
                if !merged.contains(item) {
                    merged.push(item.clone());
                }
            }
            Value::Array(merged)
        }
        (Value::Object(existing), Value::Object(new)) => {
            let mut merged = existing.clone();
            for (key, value) in new {
                let value = match merged.get(key) {
                    Some(have) => merge_of_0_15(have, value),
                    None => value.clone(),
                };
                merged.insert(key.clone(), value);
            }
            Value::Object(merged)
        }
        (_, new) => new.clone(),
    }
}

/// One random task body: it changes some paths, and gives the new cells.
fn random_body(dice: &mut Dice, task: usize, got: &[Cell]) -> (Vec<Cell>, HashSet<&'static str>) {
    let mut cells = got.to_vec();
    let mut removed = HashSet::new();
    for (path, cell) in PATHS.iter().zip(cells.iter_mut()) {
        let present = cell.as_ref().and_then(|(value, _)| value.clone());
        let array = path.ends_with('t');
        let next = match (dice.roll(10), &present) {
            // A change: a small set of values, so that two tasks can agree.
            (0..=2, _) if array => {
                let mut items = present
                    .as_ref()
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if dice.roll(3) == 0 && !items.is_empty() {
                    items.remove(0);
                } else {
                    let item = json!(dice.roll(6));
                    if !items.contains(&item) {
                        items.push(item);
                    }
                }
                json!(items)
            }
            (0..=2, _) => json!(dice.roll(4)),
            // A removal with the API, of a key and not of a part of an object.
            (3, Some(_)) if !path.starts_with("/o") => {
                removed.insert(*path);
                *cell = Some((None, task));
                continue;
            }
            // The key is only missing in the result.
            (4, Some(_)) => {
                *cell = None;
                continue;
            }
            _ => continue,
        };
        if Some(&next) != present.as_ref() {
            *cell = Some((Some(next), task));
        }
    }
    (cells, removed)
}

fn context_of(cells: &[Cell]) -> Value {
    let mut context = json!({});
    for (path, cell) in PATHS.iter().zip(cells) {
        if let Some((Some(value), _)) = cell {
            match path.strip_prefix("/o/") {
                Some(part) => context["o"][part] = value.clone(),
                None => context[&path[1..]] = value.clone(),
            }
        }
    }
    context
}

/// Runs `graphs` random graphs, in which `old` of 100 tasks save no record that
/// this version can read. Gives the count of the merges in which two
/// dependencies differed: with all records, and with one missing.
fn random_graphs(graphs: u64, old: u64) -> (u32, u32) {
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ (old << 32));
    let (mut with_records, mut without) = (0, 0);
    for graph in 0..graphs {
        let first = json!({"s": 0, "t": [0], "o": {"a": 0, "b": 0, "t": [0]}});
        let mut run = Run::new(first.clone());
        let count = 3 + dice.roll(8) as usize;
        let mut outputs: Vec<Vec<Cell>> = Vec::new();
        // Task numbers from 0. The first context is the writer `count`.
        let mut seen: Vec<HashSet<usize>> = Vec::new();
        let mut incomplete: Vec<bool> = Vec::new();
        let mut story = Vec::new();
        for task in 0..count {
            let mut parents: Vec<usize> = Vec::new();
            for _ in 0..dice.roll(4).min(task as u64) {
                let parent = dice.roll(task as u64) as usize;
                if !parents.contains(&parent) {
                    parents.push(parent);
                }
            }
            let names: Vec<String> = parents.iter().map(|p| format!("t{p}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let input = run.input(&names);
            let got = json!(input.context);
            let missing = parents.iter().any(|p| incomplete[*p]);

            let mut known = HashSet::from([task, count]);
            for parent in &parents {
                known.extend(&seen[*parent]);
            }
            seen.push(known);
            story.push(format!("t{task} {names:?} got {got}"));

            let cells: Vec<Cell> = if parents.is_empty() {
                assert_eq!(got, first);
                (0..PATHS.len())
                    .map(|n| {
                        let value = first.pointer(PATHS[n]).unwrap().clone();
                        Some((Some(value), count))
                    })
                    .collect()
            } else {
                let cells: Vec<Cell> = (0..PATHS.len())
                    .map(|path| {
                        let of: Vec<(usize, Cell)> = parents
                            .iter()
                            .map(|p| (*p, outputs[*p][path].clone()))
                            .collect();
                        model_merge(&of, &seen, task)
                    })
                    .collect();
                let differs = differ(&run.parents(&names));
                if missing {
                    // One rule for the whole merge, and it is that of 0.15.0.
                    without += u32::from(differs);
                    let contexts = parents.iter().map(|p| context_of(&outputs[*p]));
                    let expected = contexts.reduce(|a, b| merge_of_0_15(&a, &b)).unwrap();
                    assert_eq!(got, expected, "graph {graph}: {story:#?}");
                    // The writers do not matter any more: only the values.
                    PATHS
                        .iter()
                        .map(|path| Some((Some(got.pointer(path)?.clone()), count)))
                        .collect()
                } else {
                    with_records += u32::from(differs);
                    assert_eq!(got, context_of(&cells), "graph {graph}: {story:#?}");
                    cells
                }
            };

            let (cells, removed) = random_body(&mut dice, task, &cells);
            let result = context_of(&cells);
            let mut context: Context<Value> =
                Context::from_data(serde_json::from_value(result.clone()).unwrap());
            context.take_out(removed.iter().map(|path| path[1..].to_string()));
            story.push(format!("t{task} returned {result}, removed {removed:?}"));
            let id = (!context.data().is_empty()).then(UniversalUuid::new_v4);
            let (name, value) = input.changes(&format!("t{task}"), &context).of_context(id);
            let mut configuration = json!({name: value});
            let no_record = dice.roll(100) < old;
            if no_record {
                match dice.roll(3) {
                    // An earlier version saved the task.
                    0 => configuration = json!({}),
                    // An earlier version saved the task again.
                    1 => configuration[name]["context_id"] = json!("other"),
                    // A later version saved it.
                    _ => configuration[name]["version"] = json!(2),
                }
            }
            incomplete.push(missing || no_record);
            run.save(&format!("t{task}"), id, configuration, context);
            outputs.push(cells);
        }
    }
    (with_records, without)
}

#[test]
fn random_graphs_follow_the_rule() {
    let (merges, _) = random_graphs(20_000, 0);
    assert!(merges > 10_000, "only {merges} merges with a difference");
}

#[test]
fn random_graphs_with_tasks_of_an_earlier_version_never_fail() {
    let (with_records, without) = random_graphs(20_000, 15);
    assert!(with_records > 1_000, "only {with_records} with records");
    assert!(without > 1_000, "only {without} without");
    let (_, without) = random_graphs(2_000, 100);
    assert!(without > 100, "only {without} without");
}
