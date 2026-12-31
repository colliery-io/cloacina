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

//! The limit of an unpacked package archive (CLOACINA-T-1048).
//!
//! Many parts unpack a package archive (`.cloacina`): the server at upload,
//! the compiler, the loader on the server, the agent and the daemon, and
//! `cloacinactl package validate`. Each of them refuses an archive that
//! unpacks to more than this limit. The default limit is 500 MiB.
//!
//! The setting is `--max-unpacked-bytes` / `CLOACINA_MAX_UNPACKED_BYTES`.
//! A binary with the flag calls [`set_max_unpacked_bytes`] at start. A
//! process that does not (an embedded engine, the Python bindings) reads the
//! environment variable at each unpack.
//!
//! Two more limits of the archive library stay as they are: 10,000 entries,
//! and 10 times the size of the archive.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fidius_core::package::{PackageError, UnpackOptions};

/// The limit when the setting has no value: 500 MiB.
pub const DEFAULT_MAX_UNPACKED_BYTES: u64 = 500 * 1024 * 1024;

/// The environment variable of the setting.
pub const MAX_UNPACKED_BYTES_ENV: &str = "CLOACINA_MAX_UNPACKED_BYTES";

/// `0` means: not set in this process.
static MAX_UNPACKED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Set the limit for this process. Call it at start. The function refuses
/// `0`, because with it no package can unpack.
///
/// # Errors
///
/// Returns a message when `bytes` is 0.
pub fn set_max_unpacked_bytes(bytes: u64) -> Result<(), String> {
    if bytes == 0 {
        return Err(format!(
            "--max-unpacked-bytes ({MAX_UNPACKED_BYTES_ENV}) must be greater than 0"
        ));
    }
    MAX_UNPACKED_BYTES.store(bytes, Ordering::Relaxed);
    Ok(())
}

/// The largest size, in bytes, that a package archive may unpack to.
pub fn max_unpacked_bytes() -> u64 {
    resolve(
        MAX_UNPACKED_BYTES.load(Ordering::Relaxed),
        std::env::var(MAX_UNPACKED_BYTES_ENV).ok().as_deref(),
    )
}

/// The value set in the process wins; then a whole number above 0 in the
/// environment variable; then the default.
fn resolve(set: u64, env: Option<&str>) -> u64 {
    if set > 0 {
        return set;
    }
    env.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_MAX_UNPACKED_BYTES)
}

/// The value of [`MAX_UNPACKED_BYTES_ENV`] for a process that this one
/// starts (the server starts agents), so that it unpacks with the same
/// limit. `None` for the default: then the environment of the child stays as
/// it was before the setting.
pub fn child_env_value() -> Option<String> {
    child_env_value_for(max_unpacked_bytes())
}

fn child_env_value_for(max_unpacked_bytes: u64) -> Option<String> {
    (max_unpacked_bytes != DEFAULT_MAX_UNPACKED_BYTES).then(|| max_unpacked_bytes.to_string())
}

/// The unpack limits for a size limit: the entry and ratio limits are the
/// defaults of the archive library.
pub fn unpack_options_for(max_unpacked_bytes: u64) -> UnpackOptions {
    UnpackOptions {
        max_decompressed: max_unpacked_bytes,
        ..UnpackOptions::default()
    }
}

/// The unpack limits of this process.
pub fn unpack_options() -> UnpackOptions {
    unpack_options_for(max_unpacked_bytes())
}

/// Unpack a package archive into `dest` with the limits of this process.
/// Every unpack of a package archive goes through this function.
///
/// # Errors
///
/// Returns a `PackageError` when the archive is not valid, or when it unpacks
/// to more than the limits allow.
pub fn unpack_package(archive: &Path, dest: &Path) -> Result<PathBuf, PackageError> {
    fidius_core::package::unpack_package_with_options(archive, dest, &unpack_options())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_limit_default_is_500_mib() {
        assert_eq!(DEFAULT_MAX_UNPACKED_BYTES, 524_288_000);
        assert_eq!(resolve(0, None), DEFAULT_MAX_UNPACKED_BYTES);
        // The default is the default of the archive library.
        assert_eq!(
            UnpackOptions::default().max_decompressed,
            DEFAULT_MAX_UNPACKED_BYTES
        );
    }

    #[test]
    fn unpack_limit_set_value_wins_over_the_environment() {
        assert_eq!(resolve(1_000, Some("2000")), 1_000);
        assert_eq!(resolve(0, Some("2000")), 2_000);
        assert_eq!(resolve(0, Some(" 2000 ")), 2_000);
    }

    #[test]
    fn unpack_limit_bad_environment_value_gives_the_default() {
        for bad in ["", "0", "-1", "1GiB", "abc"] {
            assert_eq!(resolve(0, Some(bad)), DEFAULT_MAX_UNPACKED_BYTES, "{bad}");
        }
    }

    #[test]
    fn unpack_limit_zero_is_refused() {
        // The process value is not changed by a refused call.
        let err = set_max_unpacked_bytes(0).unwrap_err();
        assert!(err.contains("--max-unpacked-bytes"), "{err}");
        assert!(err.contains("CLOACINA_MAX_UNPACKED_BYTES"), "{err}");
    }

    #[test]
    fn unpack_limit_is_passed_to_a_child_only_when_it_is_not_the_default() {
        assert_eq!(child_env_value_for(DEFAULT_MAX_UNPACKED_BYTES), None);
        assert_eq!(
            child_env_value_for(629_145_600),
            Some("629145600".to_string())
        );
    }

    #[test]
    fn unpack_limit_keeps_the_entry_and_ratio_limits() {
        let options = unpack_options_for(1_073_741_824);
        assert_eq!(options.max_decompressed, 1_073_741_824);
        assert_eq!(options.max_entries, 10_000);
        assert_eq!(options.max_ratio, 10);
    }

    /// The unpack refuses an archive over the limit, and the same archive
    /// unpacks under a larger limit.
    #[test]
    fn unpack_limit_refuses_an_archive_over_it_and_a_larger_limit_unpacks_it() {
        let src = tempfile::tempdir().unwrap();
        let pkg = src.path().join("demo");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("package.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\
             interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
             extension = \"cloacina\"\n\n[metadata]\nlanguage = \"python\"\n",
        )
        .unwrap();
        // Bytes that do not compress, so the ratio limit is not the one hit.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let noise: Vec<u8> = (0..64 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        std::fs::write(pkg.join("data.bin"), &noise).unwrap();
        let archive = src.path().join("demo.cloacina");
        fidius_core::package::pack_package(&pkg, Some(&archive)).unwrap();

        let small = tempfile::tempdir().unwrap();
        let err = fidius_core::package::unpack_package_with_options(
            &archive,
            small.path(),
            &unpack_options_for(32 * 1024),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("exceeds limit of 32768 bytes"),
            "{err}"
        );

        let large = tempfile::tempdir().unwrap();
        let dir = fidius_core::package::unpack_package_with_options(
            &archive,
            large.path(),
            &unpack_options_for(1024 * 1024),
        )
        .unwrap();
        assert!(dir.join("data.bin").is_file());
    }

    /// An archive whose tar header says that `data.bin` has no bytes, and
    /// whose PAX record says that it has `size` bytes (CLOACINA-T-1734). A
    /// tar reader takes the size of the PAX record.
    fn archive_with_a_pax_size(path: &Path, size: usize) {
        fn header(name: &str, size: usize, kind: tar::EntryType) -> tar::Header {
            let mut header = tar::Header::new_ustar();
            header.set_path(name).unwrap();
            header.set_size(size as u64);
            header.set_mode(0o644);
            header.set_entry_type(kind);
            header.set_cksum();
            header
        }
        let mut raw = Vec::new();
        let mut put = |header: tar::Header, data: &[u8]| {
            raw.extend_from_slice(header.as_bytes());
            raw.extend_from_slice(data);
            raw.resize(raw.len().next_multiple_of(512), 0);
        };
        let manifest = b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\
                         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n";
        put(
            header("demo/package.toml", manifest.len(), tar::EntryType::Regular),
            manifest,
        );
        // A record is "<length of the record> size=<size>\n".
        let rest = format!(" size={size}\n");
        let length = (rest.len() + 1..)
            .find(|n| n.to_string().len() + rest.len() == *n)
            .unwrap();
        let record = format!("{length}{rest}");
        put(
            header("demo/pax", record.len(), tar::EntryType::XHeader),
            record.as_bytes(),
        );
        put(
            header("demo/data.bin", 0, tar::EntryType::Regular),
            &vec![0; size],
        );
        raw.resize(raw.len() + 1024, 0);

        let file = std::fs::File::create(path).unwrap();
        let mut encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::best());
        std::io::Write::write_all(&mut encoder, &raw).unwrap();
        encoder.finish().unwrap();
    }

    /// The limits count the size of a PAX record (CLOACINA-T-1734). fidius
    /// 0.6.1 counted the size of the tar header, so a small archive could
    /// fill the disk. The archive of this test unpacks to 2 MiB at most.
    #[test]
    fn unpack_limit_counts_the_size_of_a_pax_record() {
        const UNPACKED: usize = 2 * 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("demo.cloacina");
        archive_with_a_pax_size(&archive, UNPACKED);
        let packed = std::fs::metadata(&archive).unwrap().len();
        assert!(packed < 1024, "the archive has {packed} bytes");

        // Only the size limit: the ratio limit must not hide it.
        let dest = dir.path().join("size");
        let options = UnpackOptions {
            max_ratio: 0,
            ..unpack_options_for(64 * 1024)
        };
        let result =
            fidius_core::package::unpack_package_with_options(&archive, &dest, &options);
        let err = result.expect_err("an archive over the size limit must not unpack");
        assert!(err.to_string().contains("65536 bytes"), "{err}");
        assert!(!dest.join("demo/data.bin").exists());

        // The limits of a process, with the default size limit: the ratio.
        let result = unpack_package(&archive, &dir.path().join("ratio"));
        assert!(result.is_err(), "the ratio limit must refuse the archive");
    }
}
