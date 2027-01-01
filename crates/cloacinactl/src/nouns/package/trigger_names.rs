/*
 *  Copyright 2026 Colliery Software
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

//! The triggers in the source of a package, and the names that two of them
//! have (CLOACINA-T-1632).
//!
//! The check reads the source and runs none of it. It sees each `#[trigger]` of
//! the crate and each `@cloaca.trigger` at the top level of a Python module. A
//! trigger with a `#[cfg]` does not count, because two of them can be the same
//! trigger in different builds. The build and the server also refuse two
//! triggers with one name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};

use super::python_graphs::{Token, python_files, tokens_at};
use crate::shared::error::CliError;

/// The declarations with a name, as `name` and the file that has it.
type Named = Vec<(String, PathBuf)>;

/// Refuses a Rust package that has two triggers with one name.
pub(crate) fn check_rust(dir: &Path) -> Result<(), CliError> {
    let mut found = Named::new();
    let src = dir.join("src");
    read_rust_file(&src.join("lib.rs"), &src, &mut found);
    refuse_a_name_used_twice(dir, &found)
}

/// Refuses a Python package that has two triggers with one name in a module.
/// Two modules can have the same name, because the package can import only one
/// of them: the build imports the package and sees that.
pub(crate) fn check_python(dir: &Path) -> Result<(), CliError> {
    let mut files = Vec::new();
    python_files(&dir.join("workflow"), &mut files);
    files.sort();
    for file in files {
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        let found: Named = python_triggers(&source)
            .into_iter()
            .map(|name| (name, file.clone()))
            .collect();
        refuse_a_name_used_twice(dir, &found)?;
    }
    Ok(())
}

fn refuse_a_name_used_twice(dir: &Path, found: &Named) -> Result<(), CliError> {
    let mut first: HashMap<&str, &Path> = HashMap::new();
    for (name, file) in found {
        if let Some(other) = first.insert(name, file) {
            let shown = |file: &Path| file.strip_prefix(dir).unwrap_or(file).display().to_string();
            return Err(CliError::UserError(format!(
                "the package has two triggers with the name `{name}`: one in {}, and one in {}. A \
                 trigger name is unique in a tenant. Change the name of one of them.",
                shown(other),
                shown(file)
            )));
        }
    }
    Ok(())
}

/// Reads a file of the crate and the modules that it declares. `modules` is
/// the folder of those modules. A file that does not parse has no triggers:
/// the build gives the error.
fn read_rust_file(file: &Path, modules: &Path, found: &mut Named) {
    let Some(parsed) = std::fs::read_to_string(file)
        .ok()
        .and_then(|source| syn::parse_file(&source).ok())
    else {
        return;
    };
    read_items(&parsed.items, file, modules, found);
}

fn read_items(items: &[syn::Item], file: &Path, modules: &Path, found: &mut Named) {
    for item in items {
        let (attrs, ident) = match item {
            syn::Item::Fn(item) => (&item.attrs, &item.sig.ident),
            syn::Item::Struct(item) => (&item.attrs, &item.ident),
            syn::Item::Mod(item) => (&item.attrs, &item.ident),
            _ => continue,
        };
        if attrs.iter().any(|attr| attr.path().is_ident("cfg")) {
            continue;
        }
        if let syn::Item::Mod(module) = item {
            let folder = modules.join(ident.unraw().to_string());
            match &module.content {
                Some((_, items)) => read_items(items, file, &folder, found),
                None => {
                    let in_folder = folder.join("mod.rs");
                    let own = if in_folder.exists() {
                        in_folder
                    } else {
                        folder.with_extension("rs")
                    };
                    read_rust_file(&own, &folder, found);
                }
            }
            continue;
        }
        let trigger = attrs.iter().find(|attr| {
            attr.path()
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "trigger")
        });
        if let Some(syn::Meta::List(list)) = trigger.map(|attr| &attr.meta) {
            let name = name_argument
                .parse2(list.tokens.clone())
                .ok()
                .flatten()
                .unwrap_or_else(|| ident.unraw().to_string());
            found.push((name, file.to_path_buf()));
        }
    }
}

/// The value of `name = "..."` in the arguments of a `#[trigger]`.
fn name_argument(input: ParseStream) -> syn::Result<Option<String>> {
    let mut name = None;
    while !input.is_empty() {
        let key = input.call(syn::Ident::parse_any)?;
        input.parse::<syn::Token![=]>()?;
        if key == "name" {
            name = Some(input.parse::<syn::LitStr>()?.value());
        }
        while !input.is_empty() && !input.peek(syn::Token![,]) {
            input.step(|cursor| match cursor.token_tree() {
                Some((_, rest)) => Ok(((), rest)),
                None => Err(cursor.error("no token")),
            })?;
        }
        input.parse::<Option<syn::Token![,]>>()?;
    }
    Ok(name)
}

/// The names of the `@cloaca.trigger` and `@trigger` functions at the top level
/// of a module. It leaves out a name that is not a string.
fn python_triggers(source: &str) -> Vec<String> {
    let tokens = tokens_at(source);
    let word =
        |at: usize, text: &str| matches!(tokens.get(at), Some((_, Token::Word(w))) if w == text);
    let other =
        |at: usize, c: char| matches!(tokens.get(at), Some((_, Token::Other(o))) if *o == c);
    let mut names = Vec::new();
    for (at, (offset, token)) in tokens.iter().enumerate() {
        let top_level = *offset == 0 || source[..*offset].ends_with('\n');
        if *token != Token::Other('@') || !top_level {
            continue;
        }
        let open = if word(at + 1, "cloaca") && other(at + 2, '.') && word(at + 3, "trigger") {
            at + 4
        } else if word(at + 1, "trigger") {
            at + 2
        } else {
            continue;
        };
        if other(open, '(') {
            names.extend(python_trigger_name(&tokens[open + 1..]));
        }
    }
    names
}

/// Reads the arguments of the decorator, then the `def` after it.
fn python_trigger_name(tokens: &[(usize, Token)]) -> Option<String> {
    let mut depth = 0;
    let mut close = None;
    for (at, (_, token)) in tokens.iter().enumerate() {
        match token {
            Token::Other(')') if depth == 0 => {
                close = Some(at);
                break;
            }
            Token::Other('(' | '[' | '{') => depth += 1,
            Token::Other(')' | ']' | '}') => depth -= 1,
            Token::Word(key)
                if depth == 0
                    && key == "name"
                    && matches!(tokens.get(at + 1), Some((_, Token::Other('=')))) =>
            {
                return match tokens.get(at + 2) {
                    Some((_, Token::Text(name))) => Some(name.clone()),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    let after = &tokens[close? + 1..];
    let def = after
        .iter()
        .position(|(_, token)| *token == Token::Word("def".to_string()))?;
    match after.get(def + 1) {
        Some((_, Token::Word(name))) => Some(name.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, text: &str) {
        let file = dir.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    #[test]
    fn two_rust_triggers_with_one_name_are_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        write(
            dir.path(),
            "src/lib.rs",
            "mod polls;\n#[trigger(on = \"wf\", cron = \"0 * * * *\")]\npub fn nightly() {}\n",
        );
        write(
            dir.path(),
            "src/polls.rs",
            "#[cloacina_macros::trigger(on = \"wf\", config = { name = \"x\" }, name = \"nightly\")]\n\
             pub async fn watch() -> Result<TriggerResult, TriggerError> { todo!() }\n",
        );
        let reason = check_rust(dir.path()).unwrap_err().to_string();
        assert!(
            reason.contains(
                "two triggers with the name `nightly`: one in src/polls.rs, and one in src/lib.rs"
            ),
            "{reason}"
        );
    }

    #[test]
    fn rust_triggers_that_are_not_two_are_allowed() {
        let dir = tempfile::TempDir::new().unwrap();
        write(
            dir.path(),
            "src/lib.rs",
            "// #[trigger(on = \"wf\", cron = \"0 * * * *\")]\n// pub fn nightly() {}\n\
             #[trigger(on = \"wf\", cron = \"0 * * * *\")]\npub fn nightly() {}\n\
             #[cfg(feature = \"often\")]\n#[trigger(on = \"wf\", cron = \"* * * * *\", name = \"nightly\")]\n\
             pub fn often() {}\n",
        );
        // No module declares this file.
        write(
            dir.path(),
            "src/old.rs",
            "#[trigger(on = \"wf\", cron = \"0 * * * *\")]\npub fn nightly() {}\n",
        );
        check_rust(dir.path()).unwrap();
    }

    #[test]
    fn two_python_triggers_with_one_name_are_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        write(
            dir.path(),
            "workflow/demo/tasks.py",
            r#"
"""Two of @cloaca.trigger(name="nightly") in the docs."""
@cloaca.trigger(on="demo", cron="0 * * * *")
def nightly():
    pass

@cloaca.trigger(on="demo", poll_interval="5s", name='nightly')
async def watch():
    return cloaca.TriggerResult.skip()
"#,
        );
        let reason = check_python(dir.path()).unwrap_err().to_string();
        assert!(
            reason.contains("two triggers with the name `nightly`"),
            "{reason}"
        );
    }

    #[test]
    fn python_triggers_that_are_not_two_are_allowed() {
        let dir = tempfile::TempDir::new().unwrap();
        let module = r#"
@cloaca.trigger(on="demo", cron="0 * * * *")
def nightly():
    pass

# @cloaca.trigger(on="demo", name="nightly")
if OFTEN:
    @cloaca.trigger(on="demo", cron="* * * * *", name="often")
    def often():
        pass
else:
    @cloaca.trigger(on="demo", cron="0 0 * * *", name="often")
    def daily():
        pass
"#;
        write(dir.path(), "workflow/demo/tasks.py", module);
        write(dir.path(), "workflow/demo/old_tasks.py", module);
        check_python(dir.path()).unwrap();
    }
}
