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

//! The flag reference of a command line: each command and each argument of a
//! clap [`Command`], as JSON.
//!
//! `cloacina-server`, `cloacinactl`, `cloacina-agent` and `cloacina-compiler`
//! each have a hidden `emit-flags` command that prints it. `angreal docs
//! flags` writes the reference pages of the docs from it, and the release
//! gate compares the server flags with the last release through it.
//!
//! The defaults are the values clap shows in `--help`. A default under the
//! home folder of the user who runs the command is written with `~`, so the
//! output is the same on each machine.

use clap::{Arg, Command};
use serde_json::{Value, json};

/// The hidden command name each binary answers with the flag reference.
pub const EMIT_FLAGS: &str = "emit-flags";

/// The flag reference of `cmd` and of each of its subcommands, as JSON.
pub fn flag_reference(cmd: &Command) -> Value {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
    let mut commands = Vec::new();
    walk(cmd, &mut Vec::new(), home.as_deref(), &mut commands);
    json!({
        "binary": cmd.get_name(),
        "commands": commands,
    })
}

/// Print [`flag_reference`] of `cmd` to stdout, as pretty JSON.
pub fn print_flag_reference(cmd: &Command) {
    let text = serde_json::to_string_pretty(&flag_reference(cmd)).expect("JSON of strings");
    println!("{text}");
}

fn walk(cmd: &Command, path: &mut Vec<String>, home: Option<&str>, out: &mut Vec<Value>) {
    path.push(cmd.get_name().to_string());
    let about = cmd
        .get_long_about()
        .or(cmd.get_about())
        .map(|s| s.to_string().trim().to_string());
    let args: Vec<Value> = cmd
        .get_arguments()
        .filter(|a| !matches!(a.get_id().as_str(), "help" | "version"))
        .map(|a| arg_json(a, home))
        .collect();
    out.push(json!({
        "path": path.join(" "),
        "name": cmd.get_name(),
        "about": about,
        "hidden": cmd.is_hide_set(),
        "args": args,
    }));
    for sub in cmd.get_subcommands() {
        walk(sub, path, home, out);
    }
    path.pop();
}

fn arg_json(arg: &Arg, home: Option<&str>) -> Value {
    let takes_value = arg.get_action().takes_values();
    let value_names: Vec<String> = match arg.get_value_names() {
        Some(names) => names.iter().map(|n| n.to_string()).collect(),
        None if takes_value => vec![arg.get_id().as_str().to_uppercase()],
        None => Vec::new(),
    };
    let default = if arg.is_hide_default_value_set() || arg.get_default_values().is_empty() {
        None
    } else {
        let values: Vec<String> = arg
            .get_default_values()
            .iter()
            .map(|v| tidy_home(&v.to_string_lossy(), home))
            .collect();
        Some(values.join(","))
    };
    let possible: Vec<String> = if takes_value && !arg.is_hide_possible_values_set() {
        arg.get_possible_values()
            .iter()
            .filter(|p| !p.is_hide_set())
            .map(|p| p.get_name().to_string())
            .collect()
    } else {
        Vec::new()
    };
    let help = arg
        .get_long_help()
        .or(arg.get_help())
        .map(|s| s.to_string().trim().to_string());
    json!({
        "id": arg.get_id().as_str(),
        "long": arg.get_long(),
        "short": arg.get_short().map(|c| c.to_string()),
        "env": arg.get_env().map(|e| e.to_string_lossy().into_owned()),
        "default": default,
        "value_names": value_names,
        "possible_values": possible,
        "takes_value": takes_value,
        "multiple": takes_value && arg.get_num_args().is_some_and(|n| n.max_values() > 1),
        "value_delimiter": arg.get_value_delimiter().map(|c| c.to_string()),
        "positional": arg.is_positional(),
        "required": arg.is_required_set(),
        "global": arg.is_global_set(),
        "hidden": arg.is_hide_set(),
        "help": help,
    })
}

fn tidy_home(value: &str, home: Option<&str>) -> String {
    match home {
        Some(h) if value == h => "~".to_string(),
        Some(h) if value.starts_with(h) && value[h.len()..].starts_with('/') => {
            format!("~{}", &value[h.len()..])
        }
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Arg, ArgAction, Command};

    fn sample() -> Command {
        Command::new("tool")
            .about("A tool.")
            .arg(
                Arg::new("bind")
                    .long("bind")
                    .env("TOOL_BIND")
                    .default_value("127.0.0.1:8080")
                    .help("Address to bind."),
            )
            .arg(
                Arg::new("verbose")
                    .short('v')
                    .long("verbose")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("secret")
                    .long("secret")
                    .default_value("x")
                    .hide_default_value(true),
            )
            .subcommand(
                Command::new("run")
                    .about("Run it.")
                    .arg(Arg::new("name").required(true).help("The name.")),
            )
            .subcommand(Command::new("emit-flags").hide(true))
    }

    #[test]
    fn each_command_and_argument_is_listed_with_its_settings() {
        let v = flag_reference(&sample());
        assert_eq!(v["binary"], "tool");
        let commands = v["commands"].as_array().unwrap();
        let paths: Vec<&str> = commands
            .iter()
            .map(|c| c["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["tool", "tool run", "tool emit-flags"]);
        assert_eq!(commands[2]["hidden"], true);

        let root = commands[0]["args"].as_array().unwrap();
        assert_eq!(root.len(), 3, "help and version are left out");
        assert_eq!(root[0]["long"], "bind");
        assert_eq!(root[0]["env"], "TOOL_BIND");
        assert_eq!(root[0]["default"], "127.0.0.1:8080");
        assert_eq!(root[0]["help"], "Address to bind.");
        assert_eq!(root[0]["takes_value"], true);
        assert_eq!(root[1]["short"], "v");
        assert_eq!(root[1]["takes_value"], false);
        assert_eq!(root[1]["default"], Value::Null);
        assert_eq!(
            root[2]["default"],
            Value::Null,
            "a hidden default is not shown"
        );

        let run = commands[1]["args"].as_array().unwrap();
        assert_eq!(run[0]["positional"], true);
        assert_eq!(run[0]["required"], true);
        assert_eq!(run[0]["value_names"], json!(["NAME"]));
    }

    #[test]
    fn a_default_under_the_home_folder_is_written_with_a_tilde() {
        assert_eq!(
            tidy_home("/home/sam/.cloacina", Some("/home/sam")),
            "~/.cloacina"
        );
        assert_eq!(tidy_home("/home/sam", Some("/home/sam")), "~");
        assert_eq!(
            tidy_home("/home/samuel/x", Some("/home/sam")),
            "/home/samuel/x"
        );
        assert_eq!(tidy_home("/srv/x", None), "/srv/x");
    }
}
