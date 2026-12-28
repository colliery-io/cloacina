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

//! `cloacinactl package publish`: build, pack, sign when the user asks, and
//! upload a package in one command.

use std::path::Path;
use tempfile::TempDir;

use crate::GlobalOpts;
use crate::shared::error::CliError;

pub(crate) async fn run(
    globals: &GlobalOpts,
    dir: &Path,
    release: bool,
    sign: Option<&Path>,
    record_source: super::pack::RecordSource,
    vendor: &super::vendor::VendorArgs,
) -> Result<(), CliError> {
    // A key file that cannot sign stops the command before the build.
    if let Some(key_file) = sign {
        super::sign::check_signing_key(key_file)?;
    }

    // Rust: cargo build. Python: lock the dependencies, and with --vendor
    // vendor them (CLOACINA-T-1048, CLOACINA-T-1073).
    // build::run branches on [metadata].language (CLOACINA-T-0665).
    super::build::run(dir, release, vendor)?;

    let tmp = TempDir::new().map_err(CliError::Io)?;
    let pkg_path = tmp.path().join("package.cloacina");
    // pack_to validates the Python layout before archiving, and records the
    // source from git (CLOACINA-T-1372), as `package pack` does.
    let produced = super::pack::pack_to(dir, Some(&pkg_path), record_source)?;

    // CLOACINA-T-1062: `--sign` signs the archive that was just built, on
    // this machine, and the signature goes with the upload. With no `--sign`
    // the upload has no signature.
    let signature = match sign {
        Some(key_file) => Some(super::sign::UploadSignature::Made(
            super::sign::sign_archive(&produced, key_file)?,
        )),
        None => None,
    };
    super::upload::run(globals, &produced, signature).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    use crate::nouns::package::pack::RecordSource;
    use crate::nouns::package::vendor::VendorArgs;

    /// The Python block of the how-to "Subscribe a workflow to a reactor"
    /// that declares a subscription in a package.
    fn how_to_module() -> String {
        let page = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../docs/src/content/docs/how-to/embed/subscribe-workflow-to-reactor.md"),
        )
        .unwrap();
        page.split("```python\n")
            .skip(1)
            .filter_map(|block| block.split("```").next())
            .find(|block| block.contains("cloaca.workflow(triggers="))
            .expect("the how-to shows a Python package that subscribes")
            .to_string()
    }

    fn write_package(dir: &Path, metadata: &str, module: &str) {
        std::fs::create_dir_all(dir.join("workflow/prices")).unwrap();
        std::fs::write(
            dir.join("package.toml"),
            format!("[package]\nname = \"prices\"\nversion = \"0.1.0\"\n\n[metadata]\n{metadata}"),
        )
        .unwrap();
        std::fs::write(dir.join("workflow/prices/__init__.py"), "").unwrap();
        std::fs::write(dir.join("workflow/prices/tasks.py"), module).unwrap();
    }

    /// A server that takes one upload. It gives back the request line and the
    /// size of the body.
    fn upload_stub() -> (String, std::thread::JoinHandle<(String, usize)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut length = 0usize;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" || header.is_empty() {
                    break;
                }
                if let Some((key, value)) = header.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0u8; length]).unwrap();
            let answer = r#"{"package_id":"00000000-0000-0000-0000-000000000001"}"#;
            write!(
                stream,
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len(),
            )
            .unwrap();
            (request_line.trim_end().to_string(), length)
        });
        (url, handle)
    }

    async fn publish(dir: &Path, server: &str) -> Result<(), CliError> {
        let globals = GlobalOpts {
            verbose: false,
            home: dir.join("no-home"),
            profile: None,
            server: Some(server.to_string()),
            api_key: Some("clk_test".to_string()),
            tenant: None,
            json: false,
            output: None,
            no_color: true,
        };
        run(
            &globals,
            dir,
            false,
            None,
            RecordSource::Off,
            &VendorArgs::default(),
        )
        .await
    }

    /// CLOACINA-T-1666: `validate`, `pack` and `publish` accept the Python
    /// package of the how-to, a workflow that subscribes to a reactor.
    #[tokio::test]
    async fn the_reactor_subscription_of_the_how_to_is_published() {
        let tmp = TempDir::new().unwrap();
        let pkg = tmp.path().join("prices");
        write_package(&pkg, "workflow_name = \"prices\"\n", &how_to_module());

        super::super::validate::run(&pkg, None).unwrap();
        super::super::pack::pack_to(
            &pkg,
            Some(&tmp.path().join("prices.cloacina")),
            RecordSource::Off,
        )
        .unwrap();
        let (server, request) = upload_stub();
        publish(&pkg, &server).await.unwrap();
        let (line, length) = request.join().unwrap();
        assert_eq!(line, "POST /v1/tenants/public/workflows HTTP/1.1");
        assert!(length > 0);
    }

    /// CLOACINA-T-1666: the three commands say the same of a package that
    /// builds a graph. Without `graph_name` each one refuses it. With
    /// `graph_name`, also beside a `workflow_name`, each one accepts it.
    #[tokio::test]
    async fn the_commands_agree_on_a_package_that_builds_a_graph() {
        let module = "import cloaca\nwith cloaca.ComputationGraphBuilder(\"prices\"):\n    pass\n";
        for (metadata, accepted) in [
            ("workflow_name = \"prices\"\n", false),
            ("graph_name = \"prices\"\n", true),
            (
                "workflow_name = \"prices\"\ngraph_name = \"prices\"\n",
                true,
            ),
        ] {
            let tmp = TempDir::new().unwrap();
            let pkg = tmp.path().join("prices");
            write_package(&pkg, metadata, module);
            let archive = tmp.path().join("prices.cloacina");

            let (server, _request) = upload_stub();
            for result in [
                super::super::validate::run(&pkg, None),
                super::super::pack::pack_to(&pkg, Some(&archive), RecordSource::Off).map(|_| ()),
                publish(&pkg, &server).await,
            ] {
                match result {
                    Ok(()) => assert!(accepted, "accepted: {metadata}"),
                    Err(e) => {
                        assert!(!accepted, "refused: {metadata}: {e}");
                        assert!(e.to_string().contains("graph_name"), "{e}");
                    }
                }
            }
        }
    }
}
