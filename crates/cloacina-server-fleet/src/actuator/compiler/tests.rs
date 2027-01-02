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

//! The unit tests of `compiler`.

use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::actuator::kubernetes::tenant_namespace;
use crate::actuator::namespaces::DEFAULT_NAMESPACE_PREFIX;
use crate::actuator::namespaces::fake::{FakeCluster, FakeRecords, namespaces, namespaces_of};

type Applied = (KubeKind, String, String, serde_json::Value);

const URL: &str = "postgres://cloacina:s3cret@db.example:6432/cloacina";
const ID: &str = "6f1c1d4e-2b0a-4c33-9d7e-0b6a5a1f2c3d";

/// A fake [`CompilerKubeOps`]: Jobs, a Secret, claims, and a record of each
/// call.
#[derive(Default)]
struct FakeKube {
    /// The database URL in the Secret. `None`: no Secret.
    secret: Mutex<Option<String>>,
    applied: Mutex<Vec<Applied>>,
    deleted: Mutex<Vec<(KubeKind, String, String)>>,
    /// The patches to a Secret that exists.
    patches: Mutex<Vec<serde_json::Value>>,
    /// The claims that exist: `(namespace, name)` to the manifest.
    claims: Mutex<Vec<(String, String, serde_json::Value)>>,
    claims_made: Mutex<u32>,
    claim_deletes: Mutex<u32>,
    /// The Jobs that exist.
    jobs: Mutex<Vec<BuildJob>>,
    /// The manifests of the Jobs that the build side made.
    created: Mutex<Vec<serde_json::Value>>,
    deleted_jobs: Mutex<Vec<(String, String)>>,
    /// How the pod of a Job ended, by Job name.
    pod_ends: Mutex<HashMap<String, PodEnd>>,
}

impl FakeKube {
    fn applied_kinds(&self) -> Vec<KubeKind> {
        self.applied.lock().unwrap().iter().map(|a| a.0).collect()
    }
    fn job(&self, tenant: &str, build: &str, status: JobStatus) {
        self.jobs.lock().unwrap().push(BuildJob {
            namespace: tenant_namespace(tenant),
            name: format!("{BUILD_JOB_PREFIX}{build}"),
            tenant_id: tenant.to_string(),
            build: build.to_string(),
            status,
            memory_limit: None,
            deadline_s: None,
        });
    }
}

#[async_trait]
impl CompilerKubeOps for FakeKube {
    async fn apply(
        &self,
        kind: KubeKind,
        namespace: &str,
        name: &str,
        manifest: &serde_json::Value,
    ) -> Result<(), ActuatorError> {
        self.applied.lock().unwrap().push((
            kind,
            namespace.to_string(),
            name.to_string(),
            manifest.clone(),
        ));
        if kind == KubeKind::Secret && name == COMPILER_SECRET_NAME {
            // An apply makes the Secret when it is absent.
            let value = manifest["stringData"][COMPILER_SECRET_KEY]
                .as_str()
                .unwrap_or_default();
            *self.secret.lock().unwrap() = Some(value.to_string());
        }
        Ok(())
    }
    async fn delete(
        &self,
        kind: KubeKind,
        namespace: &str,
        name: &str,
    ) -> Result<(), ActuatorError> {
        self.deleted
            .lock()
            .unwrap()
            .push((kind, namespace.to_string(), name.to_string()));
        Ok(())
    }
    async fn patch_secret_if_present(
        &self,
        _namespace: &str,
        _name: &str,
        patch: &serde_json::Value,
    ) -> Result<bool, ActuatorError> {
        let mut secret = self.secret.lock().unwrap();
        match secret.as_mut() {
            // A patch makes nothing.
            None => Ok(false),
            Some(value) => {
                if let Some(new) = patch["stringData"][COMPILER_SECRET_KEY].as_str() {
                    *value = new.to_string();
                }
                self.patches.lock().unwrap().push(patch.clone());
                Ok(true)
            }
        }
    }
    async fn ensure_claim(
        &self,
        namespace: &str,
        name: &str,
        manifest: &serde_json::Value,
    ) -> Result<bool, ActuatorError> {
        let mut claims = self.claims.lock().unwrap();
        if claims.iter().any(|c| c.0 == namespace && c.1 == name) {
            return Ok(false);
        }
        claims.push((namespace.to_string(), name.to_string(), manifest.clone()));
        *self.claims_made.lock().unwrap() += 1;
        Ok(true)
    }
    async fn delete_claim(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
        *self.claim_deletes.lock().unwrap() += 1;
        self.claims
            .lock()
            .unwrap()
            .retain(|c| !(c.0 == namespace && c.1 == name));
        Ok(())
    }
    async fn list_jobs(&self) -> Result<Vec<BuildJob>, ActuatorError> {
        Ok(self.jobs.lock().unwrap().clone())
    }
    async fn create_job(
        &self,
        namespace: &str,
        manifest: &serde_json::Value,
    ) -> Result<(), ActuatorError> {
        self.created.lock().unwrap().push(manifest.clone());
        let labels = &manifest["metadata"]["labels"];
        self.jobs.lock().unwrap().push(
            BuildJob {
                namespace: namespace.to_string(),
                name: manifest["metadata"]["name"].as_str().unwrap().to_string(),
                tenant_id: labels[LABEL_TENANT].as_str().unwrap().to_string(),
                build: labels[LABEL_BUILD].as_str().unwrap().to_string(),
                status: JobStatus::Active,
                memory_limit:
                    manifest["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]
                        ["memory"]
                        .as_str()
                        .map(str::to_string),
                deadline_s: manifest["spec"]["activeDeadlineSeconds"].as_u64(),
            },
        );
        Ok(())
    }
    async fn delete_job(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
        self.deleted_jobs
            .lock()
            .unwrap()
            .push((namespace.to_string(), name.to_string()));
        self.jobs
            .lock()
            .unwrap()
            .retain(|j| !(j.namespace == namespace && j.name == name));
        Ok(())
    }
    async fn pod_end(&self, _namespace: &str, job: &str) -> Result<Option<PodEnd>, ActuatorError> {
        Ok(self.pod_ends.lock().unwrap().get(job).cloned())
    }
}

/// A fake [`BuildCredentials`]: `<tenant>$build$cloacina` and a numbered password.
#[derive(Default)]
struct FakeCredentials {
    issued: Mutex<Vec<String>>,
    /// The builder keys (CLOACINA-T-1779). A tenant that is not here has none.
    builder_keys: Mutex<std::collections::HashMap<String, BuilderKey>>,
    /// The changes of the author keys.
    authors: AtomicU32,
}

/// The author keys of `tenant` after `changes` changes.
fn authors_of(tenant: &str, changes: u32) -> String {
    format!("authors of {tenant}, {changes}")
}

impl FakeCredentials {
    /// Gives `tenant` a new builder key, and returns its private text.
    fn new_builder_key(&self, tenant: &str) -> String {
        let key = BuilderKey::generate();
        let text = key.to_secret_text();
        self.builder_keys
            .lock()
            .unwrap()
            .insert(tenant.to_string(), key);
        text
    }
}

#[async_trait]
impl BuildCredentials for FakeCredentials {
    async fn issue(
        &self,
        tenant_id: &str,
    ) -> Result<cloacina::database::BuildCredential, ActuatorError> {
        let mut issued = self.issued.lock().unwrap();
        issued.push(tenant_id.to_string());
        Ok(cloacina::database::BuildCredential {
            role: cloacina::database::build_role_name(tenant_id, "cloacina"),
            password: format!("buildpw{}", issued.len()),
        })
    }

    async fn keys(&self, tenant_id: &str) -> Result<BuildKeys, ActuatorError> {
        Ok(BuildKeys {
            builder: self.builder_keys.lock().unwrap().get(tenant_id).cloned(),
            authors: authors_of(tenant_id, self.authors.load(Ordering::SeqCst)),
        })
    }
}

fn settings() -> CompilerSettings {
    CompilerSettings::with_database_url(URL)
}

fn package() -> BuildRun {
    BuildRun::Package {
        id: ID.parse().unwrap(),
        name: "acme_etl".to_string(),
        limits: BuildLimits::default(),
    }
}

fn job(s: &CompilerSettings) -> serde_json::Value {
    build_job_manifest(
        "cloacina-tenant-acme",
        "acme",
        &package(),
        s,
        &s.default_build_resources(),
    )
}

fn builds(ops: Arc<FakeKube>, settings: CompilerSettings) -> KubeBuilds {
    builds_with(ops, settings, Arc::new(FakeCredentials::default()))
}

fn builds_with(
    ops: Arc<FakeKube>,
    settings: CompilerSettings,
    credentials: Arc<FakeCredentials>,
) -> KubeBuilds {
    KubeBuilds::new(
        ops,
        settings,
        true,
        "kube-system".to_string(),
        credentials,
        Arc::new(FakeSources::default()),
        namespaces(),
    )
}

/// Fake [`PackageSourceReader`] (CLOACINA-T-1483): the sources of each
/// tenant, or an error for every tenant.
#[derive(Default)]
struct FakeSources {
    by_tenant: HashMap<String, Vec<crate::package_sources::PackageSource>>,
    fail: bool,
}

#[async_trait]
impl PackageSourceReader for FakeSources {
    async fn sources(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<crate::package_sources::PackageSource>, ActuatorError> {
        if self.fail {
            return Err(ActuatorError::Substrate(
                "the credential of package source 'corp-git' does not decrypt".to_string(),
            ));
        }
        Ok(self.by_tenant.get(tenant_id).cloned().unwrap_or_default())
    }
}

fn start(tenant: &str, run: BuildRun, new_credential: bool) -> BuildStart {
    BuildStart {
        tenant_id: tenant.to_string(),
        run,
        new_credential,
    }
}

fn args_of(m: &serde_json::Value) -> Vec<String> {
    m["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect()
}

fn pair(args: &[String], flag: &str) -> String {
    let i = args.iter().position(|a| a == flag).expect(flag);
    args[i + 1].clone()
}

fn env_of(m: &serde_json::Value) -> Vec<serde_json::Value> {
    m["spec"]["template"]["spec"]["containers"][0]["env"]
        .as_array()
        .unwrap()
        .clone()
}

fn env_value(m: &serde_json::Value, name: &str) -> serde_json::Value {
    env_of(m)
        .into_iter()
        .find(|e| e["name"] == name)
        .map(|e| e["value"].clone())
        .unwrap_or_else(|| panic!("no env {name}"))
}

fn mounts_of(m: &serde_json::Value) -> Vec<(String, String)> {
    m["spec"]["template"]["spec"]["containers"][0]["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap().to_string(),
                v["mountPath"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

// -- the Job (CLOACINA-T-1409) --------------------------------------------

/// The Job of one build: one pod, no retry, a node loss that does not count,
/// and the deadline and the TTL as backstops.
#[test]
fn the_job_runs_one_build_once() {
    let m = job(&settings());
    assert_eq!(m["apiVersion"], "batch/v1");
    assert_eq!(m["kind"], "Job");
    assert_eq!(m["metadata"]["name"], format!("cloacina-build-{ID}"));
    assert_eq!(m["metadata"]["namespace"], "cloacina-tenant-acme");
    let labels = &m["metadata"]["labels"];
    assert_eq!(labels["cloacina.tenant"], "acme");
    assert_eq!(labels["cloacina.build"], ID);
    assert_eq!(labels["app.kubernetes.io/name"], "cloacina-compiler");
    assert_eq!(m["spec"]["template"]["metadata"]["labels"], *labels);

    let spec = &m["spec"];
    assert_eq!(spec["backoffLimit"], 0);
    assert_eq!(spec["ttlSecondsAfterFinished"], 3600);
    // The compiler's default build timeout, 600 s, and 420 s more.
    assert_eq!(spec["activeDeadlineSeconds"], 1020);
    assert_eq!(
        spec["podFailurePolicy"],
        serde_json::json!({ "rules": [
            { "action": "Ignore", "onPodConditions": [{ "type": "DisruptionTarget", "status": "True" }] },
            { "action": "FailJob", "onExitCodes": {
                "containerName": "cloacina-compiler", "operator": "NotIn", "values": [0] } },
        ]})
    );
    let pod = &spec["template"]["spec"];
    assert_eq!(pod["restartPolicy"], "Never");
    assert_eq!(pod["automountServiceAccountToken"], false);

    let mut s = settings();
    s.build_timeout_s = Some(1800);
    assert_eq!(job(&s)["spec"]["activeDeadlineSeconds"], 2220);

    // The manifest is a Job the API reads: no field is lost.
    let typed: k8s_openapi::api::batch::v1::Job = serde_json::from_value(m.clone()).unwrap();
    let back = serde_json::to_value(&typed).unwrap();
    assert_eq!(back, m);
    for cache in [CacheKind::None, CacheKind::Volume] {
        let mut s = settings();
        s.cache.kind = cache;
        s.python.index_url = Some("https://pypi.example.com/simple".to_string());
        s.extra_ca_bundle = Some("PEM".to_string());
        let m = job(&s);
        let typed: k8s_openapi::api::batch::v1::Job = serde_json::from_value(m.clone()).unwrap();
        assert_eq!(serde_json::to_value(&typed).unwrap(), m, "{cache:?}");
    }
}

#[test]
fn the_job_pod_has_the_build_resources_and_cargo_jobs() {
    let m = job(&settings());
    let container = &m["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(
        container["resources"],
        serde_json::json!({
            "requests": { "cpu": "1", "memory": "4Gi" },
            "limits": { "cpu": "2", "memory": "6Gi" },
        })
    );
    assert_eq!(env_value(&m, "CARGO_BUILD_JOBS"), "2");
    let args = args_of(&m);
    assert_eq!(pair(&args, "--build-rlimit-mem"), "8G");
    assert_eq!(pair(&args, "--build-id"), ID);
    assert_eq!(pair(&args, "--tenant-schema"), "acme");
    // A one-shot build binds nothing and polls nothing.
    assert!(
        !args
            .iter()
            .any(|a| a == "--bind" || a == "--poll-interval-ms")
    );

    let mut s = settings();
    s.resources.cpu_limit = "1500m".to_string();
    assert_eq!(env_value(&job(&s), "CARGO_BUILD_JOBS"), "2");
    s.resources.cpu_limit = "0.5".to_string();
    assert_eq!(env_value(&job(&s), "CARGO_BUILD_JOBS"), "1");
}

#[test]
fn a_maintenance_job_runs_the_maintenance_mode() {
    let m = build_job_manifest(
        "ns",
        "acme",
        &BuildRun::Maintenance { limits: vec![] },
        &settings(),
        &settings().default_build_resources(),
    );
    let name = m["metadata"]["name"].as_str().unwrap();
    assert!(name.starts_with("cloacina-build-maintenance-"), "{name}");
    assert!(name.len() <= 63);
    assert_eq!(m["metadata"]["labels"]["cloacina.build"], "maintenance");
    let args = args_of(&m);
    assert_eq!(args[0], "--maintenance");
    assert!(!args.iter().any(|a| a == "--build-id"));
    // Two maintenance Jobs do not share a name.
    let other = build_job_manifest(
        "ns",
        "acme",
        &BuildRun::Maintenance { limits: vec![] },
        &settings(),
        &settings().default_build_resources(),
    );
    assert_ne!(m["metadata"]["name"], other["metadata"]["name"]);
}

#[test]
fn the_job_is_the_tenants_build_and_hardened() {
    let mut s = settings();
    s.cache.kind = CacheKind::None;
    s.image = "registry.example/cloacina-compiler:1.2.3".to_string();
    s.cargo_flags = vec!["build".to_string(), "--lib".to_string()];
    s.build_timeout_s = Some(900);
    s.vendor_dir = Some("/opt/vendor".to_string());
    let m = job(&s);

    let pod = &m["spec"]["template"]["spec"];
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    assert_eq!(pod["securityContext"]["runAsUser"], 10001);
    assert_eq!(
        pod["securityContext"]["seccompProfile"]["type"],
        "RuntimeDefault"
    );
    let container = &pod["containers"][0];
    assert_eq!(
        container["image"],
        "registry.example/cloacina-compiler:1.2.3"
    );
    let sc = &container["securityContext"];
    assert_eq!(sc["allowPrivilegeEscalation"], false);
    assert_eq!(sc["readOnlyRootFilesystem"], true);
    assert_eq!(sc["capabilities"]["drop"][0], "ALL");

    let args = args_of(&m);
    assert_eq!(pair(&args, "--cargo-target-dir"), "/workspace/target");
    assert_eq!(pair(&args, "--home"), "/var/cloacina/home");
    assert_eq!(pair(&args, "--build-timeout-s"), "900");
    assert!(args.contains(&"--cargo-flags-replace=build".to_string()));
    assert!(args.contains(&"--cargo-flags-replace=--lib".to_string()));
    assert_eq!(env_value(&m, "CLOACINA_COMPILER_VENDOR_DIR"), "/opt/vendor");
}

/// CLOACINA-T-1409: the cache `none` puts the cargo home, the target directory
/// and the uv cache on emptyDirs.
#[test]
fn cache_none_puts_the_three_caches_on_empty_dirs() {
    let mut s = settings();
    s.cache.kind = CacheKind::None;
    assert!(!s.uses_cache_claim());
    let m = job(&s);
    assert_eq!(
        mounts_of(&m),
        [
            ("home", "/var/cloacina/home"),
            ("cargo-home", "/var/cloacina/cargo"),
            ("target", "/workspace/target"),
            ("tmp", "/tmp"),
            ("uv-cache", "/var/cloacina/uv-cache"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    let pod = &m["spec"]["template"]["spec"];
    let volumes = pod["volumes"].as_array().unwrap();
    // The five of the build, then the three of the fetch container
    // (CLOACINA-T-1484).
    assert_eq!(volumes.len(), 8);
    assert!(volumes[..5].iter().all(|v| v.get("emptyDir").is_some()));
    assert_eq!(volumes[2]["emptyDir"]["sizeLimit"], "8Gi");
    assert!(pod.get("affinity").is_none());
    assert_eq!(env_value(&m, "CARGO_HOME"), "/var/cloacina/cargo");
    assert_eq!(
        env_value(&m, "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR"),
        "/var/cloacina/uv-cache"
    );
}

/// CLOACINA-T-1409: the cache `volume` (the default) mounts the claim, with a
/// target folder for each package name. With ReadWriteOnce, the build pods of
/// a tenant go to one node.
#[test]
fn cache_volume_mounts_the_claim_with_a_target_folder_per_package() {
    let s = settings();
    assert_eq!(s.cache.kind, CacheKind::Volume);
    assert!(s.uses_cache_claim());
    let m = job(&s);
    assert_eq!(
        mounts_of(&m),
        [
            ("home", "/var/cloacina/home"),
            ("tmp", "/tmp"),
            ("cache", "/var/cloacina/cache"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    let pod = &m["spec"]["template"]["spec"];
    assert_eq!(
        pod["volumes"][2]["persistentVolumeClaim"]["claimName"],
        COMPILER_CACHE_CLAIM_NAME
    );
    let args = args_of(&m);
    assert_eq!(
        pair(&args, "--cargo-target-dir"),
        "/var/cloacina/cache/target/acme_etl"
    );
    assert_eq!(env_value(&m, "CARGO_HOME"), "/var/cloacina/cache/cargo");
    assert_eq!(
        env_value(&m, "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR"),
        "/var/cloacina/cache/uv"
    );
    assert_eq!(
        pod["affinity"],
        serde_json::json!({ "podAffinity": {
            "requiredDuringSchedulingIgnoredDuringExecution": [{
                "labelSelector": { "matchLabels": {
                    "app.kubernetes.io/name": "cloacina-compiler",
                    "cloacina.tenant": "acme",
                } },
                "topologyKey": "kubernetes.io/hostname",
            }]
        } })
    );

    // A name with other characters still gives one folder.
    let odd = BuildRun::Package {
        id: ID.parse().unwrap(),
        name: "../a b".to_string(),
        limits: BuildLimits::default(),
    };
    let args = s.build_args("acme", &odd, true, &s.default_build_resources());
    assert_eq!(
        pair(&args, "--cargo-target-dir"),
        "/var/cloacina/cache/target/.._a_b"
    );

    // ReadWriteMany: no affinity.
    let mut many = settings();
    many.cache.access_mode = CacheAccessMode::ReadWriteMany;
    assert!(
        job(&many)["spec"]["template"]["spec"]
            .get("affinity")
            .is_none()
    );
    let claim = compiler_cache_claim_manifest("ns", "acme", &many.cache);
    assert_eq!(
        claim["spec"]["accessModes"],
        serde_json::json!(["ReadWriteMany"])
    );
}

#[test]
fn the_claim_manifest_uses_the_default_class_unless_one_is_set() {
    let claim = compiler_cache_claim_manifest(
        "cloacina-tenant-acme",
        "acme",
        &BuildCacheSettings::default(),
    );
    assert_eq!(claim["kind"], "PersistentVolumeClaim");
    assert_eq!(claim["metadata"]["name"], COMPILER_CACHE_CLAIM_NAME);
    assert_eq!(claim["metadata"]["labels"]["cloacina.tenant"], "acme");
    assert_eq!(
        claim["spec"]["accessModes"],
        serde_json::json!(["ReadWriteOnce"])
    );
    assert_eq!(claim["spec"]["resources"]["requests"]["storage"], "20Gi");
    assert!(claim["spec"].get("storageClassName").is_none());

    let claim = compiler_cache_claim_manifest(
        "ns",
        "acme",
        &BuildCacheSettings {
            size: "50Gi".to_string(),
            storage_class: Some("fast-ssd".to_string()),
            ..BuildCacheSettings::default()
        },
    );
    assert_eq!(claim["spec"]["storageClassName"], "fast-ssd");
    assert_eq!(claim["spec"]["resources"]["requests"]["storage"], "50Gi");
}

#[test]
fn an_unhardened_job_uses_the_image_as_it_is() {
    let mut s = settings();
    s.hardened = false;
    assert!(!s.uses_cache_claim());
    let m = job(&s);
    let pod = &m["spec"]["template"]["spec"];
    assert!(pod.get("securityContext").is_none());
    assert!(pod.get("volumes").is_none());
    assert!(pod.get("affinity").is_none());
    assert!(pod["containers"][0].get("volumeMounts").is_none());
    assert!(!args_of(&m).iter().any(|a| a == "--home"));
    assert_eq!(
        pair(&args_of(&m), "--cargo-target-dir"),
        "/workspace/target"
    );
    // The token stays out either way.
    assert_eq!(pod["automountServiceAccountToken"], false);
}

/// CLOACINA-T-1398: with the extra CA certificates of the server, the build
/// pod mounts the Secret, and the variable names the file. This applies with
/// and without hardening.
#[test]
fn the_build_pod_mounts_the_extra_ca_bundle_only_when_set() {
    let has_env = |m: &serde_json::Value| {
        env_of(m).iter().any(|e| {
            e["name"] == "CLOACINA_EXTRA_CA_BUNDLE"
                && e["value"] == "/etc/cloacina/extra-ca/ca-bundle.pem"
        })
    };
    let has_mount = |m: &serde_json::Value| {
        let pod = &m["spec"]["template"]["spec"];
        pod["volumes"].as_array().is_some_and(|v| {
            v.iter()
                .any(|v| v["secret"]["secretName"] == "cloacina-extra-ca-bundle")
        })
    };
    let plain = job(&settings());
    assert!(!has_env(&plain) && !has_mount(&plain));
    for hardened in [true, false] {
        let s = CompilerSettings {
            hardened,
            extra_ca_bundle: Some("PEM".to_string()),
            ..settings()
        };
        let m = job(&s);
        assert!(has_env(&m), "hardened {hardened}");
        assert!(has_mount(&m), "hardened {hardened}");
    }
    let secret = extra_ca_secret_manifest("cloacina-tenant-acme", "PEM");
    assert_eq!(secret["metadata"]["name"], "cloacina-extra-ca-bundle");
    assert_eq!(secret["stringData"]["ca-bundle.pem"], "PEM");
}

/// CLOACINA-T-1497: the server has an extra CA file. Then the init
/// container `fetch` mounts the Secret and gets the variable too. Thus
/// git, cargo and uv in the fetch trust the extra CAs. This applies to a
/// package build and a maintenance build. With no file, neither
/// container has them.
#[test]
fn the_fetch_container_mounts_the_extra_ca_bundle_only_when_set() {
    let mount = ("extra-ca".to_string(), "/etc/cloacina/extra-ca".to_string());
    let has_env = |c: &serde_json::Value| {
        c["env"].as_array().is_some_and(|env| {
            env.iter().any(|e| {
                e["name"] == "CLOACINA_EXTRA_CA_BUNDLE"
                    && e["value"] == "/etc/cloacina/extra-ca/ca-bundle.pem"
            })
        })
    };
    let runs = [
        package(),
        BuildRun::Maintenance {
            limits: vec![BuildLimits::default()],
        },
    ];
    for run in &runs {
        for bundle in [None, Some("PEM".to_string())] {
            let s = CompilerSettings {
                extra_ca_bundle: bundle.clone(),
                ..settings()
            };
            let m = build_job_manifest(
                "cloacina-tenant-acme",
                "acme",
                run,
                &s,
                &s.default_build_resources(),
            );
            let pod = &m["spec"]["template"]["spec"];
            let fetch = &pod["initContainers"][0];
            assert_eq!(fetch["name"], FETCH_CONTAINER_NAME);
            let set = bundle.is_some();
            for container in [fetch, &pod["containers"][0]] {
                let name = &container["name"];
                assert_eq!(has_env(container), set, "{name}: the variable");
                let mounted = mounts_named(container).contains(&mount);
                assert_eq!(mounted, set, "{name}: the mount");
                if set {
                    let m = container["volumeMounts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|v| v["name"] == "extra-ca")
                        .unwrap();
                    assert_eq!(m["readOnly"], true, "{name}");
                }
            }
            let volumes = pod["volumes"].as_array().unwrap();
            let ca_volumes = volumes.iter().filter(|v| v["name"] == "extra-ca").count();
            assert_eq!(
                ca_volumes,
                usize::from(set),
                "one volume for both containers"
            );
        }
    }
}

#[test]
fn the_database_url_is_only_in_the_secret() {
    let s = settings();
    let m = job(&s);
    let text = m.to_string();
    assert!(!text.contains("s3cret"), "the URL is in the Job");
    assert!(!text.contains("--database-url"));
    let env = &env_of(&m)[0];
    assert_eq!(env["name"], "DATABASE_URL");
    assert_eq!(
        env["valueFrom"]["secretKeyRef"]["name"],
        COMPILER_SECRET_NAME
    );
    assert_eq!(env["valueFrom"]["secretKeyRef"]["key"], COMPILER_SECRET_KEY);
    let secret = database_secret_manifest("cloacina-tenant-acme", URL);
    assert_eq!(secret["stringData"][COMPILER_SECRET_KEY], URL);
    let policy = compiler_network_policy_manifest("cloacina-tenant-acme", "kube-system", &s);
    assert!(!policy.to_string().contains("s3cret"));
    assert!(!format!("{s:?}").contains("s3cret"));
}

// -- the Python settings (CLOACINA-T-1117) -------------------------------

fn python_settings() -> CompilerSettings {
    let mut s = settings();
    s.python = TenantPythonSettings {
        platforms: vec!["x86_64-linux".to_string()],
        version: Some("3.12".to_string()),
        index_url: Some("https://robin:idx-pw@pypi.example.com/simple".to_string()),
        wheel_dir: Some("/opt/wheels".to_string()),
        offline: false,
        uv_cache_dir: None,
        cache_size: "6Gi".to_string(),
    };
    s.home_size = "5Gi".to_string();
    s.cache.kind = CacheKind::None;
    s
}

#[test]
fn the_build_gets_the_python_settings() {
    let s = python_settings();
    let m = build_job_manifest(
        "cloacina-tenant-public",
        "public",
        &package(),
        &s,
        &s.default_build_resources(),
    );
    assert_eq!(
        env_value(&m, "CLOACINA_COMPILER_PYTHON_PLATFORMS"),
        "x86_64-linux"
    );
    assert_eq!(env_value(&m, "CLOACINA_COMPILER_PYTHON_VERSION"), "3.12");
    assert_eq!(
        env_value(&m, "CLOACINA_COMPILER_PYTHON_WHEEL_DIR"),
        "/opt/wheels"
    );
    let volumes = m["spec"]["template"]["spec"]["volumes"].as_array().unwrap();
    assert_eq!(volumes[0]["emptyDir"]["sizeLimit"], "5Gi");
    assert_eq!(volumes[4]["emptyDir"]["sizeLimit"], "6Gi");
}

/// CLOACINA-T-1728: both containers of a build Job get the folders that a
/// package can name. Without the setting, neither gets the variable.
#[test]
fn both_containers_of_a_build_get_the_allowed_folders() {
    let mut s = settings();
    for folders in [vec![], vec!["/workspace/providers", "/srv/crates"]] {
        s.allow_local_paths = folders.iter().map(ToString::to_string).collect();
        let m = build_job_manifest(
            "cloacina-tenant-public",
            "public",
            &package(),
            &s,
            &s.default_build_resources(),
        );
        for container in ["initContainers", "containers"] {
            let value = m["spec"]["template"]["spec"][container][0]["env"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"] == "CLOACINA_COMPILER_ALLOW_LOCAL_PATH")
                .map(|e| e["value"].as_str().unwrap());
            let expected = (!folders.is_empty()).then_some("/workspace/providers,/srv/crates");
            assert_eq!(value, expected, "{container}");
        }
    }
}

/// CLOACINA-T-1484: the Python index URL of the server is in no Job and
/// in no compiler Secret, for `public` too. The fetch container reads it
/// from the package sources Secret (CLOACINA-T-1483 puts it there for
/// `public` only). The compiler Secret writes the key empty, which clears
/// the copy of an older server.
#[test]
fn the_server_python_index_is_in_no_job_and_no_compiler_secret() {
    let s = python_settings();
    for tenant in ["public", "acme"] {
        let m = build_job_manifest("ns", tenant, &package(), &s, &s.default_build_resources());
        for container in ["containers", "initContainers"] {
            let env = m["spec"]["template"]["spec"][container][0]["env"]
                .as_array()
                .unwrap();
            assert!(
                !env.iter()
                    .any(|e| e["name"] == "CLOACINA_COMPILER_PYTHON_INDEX_URL"),
                "{tenant} {container}"
            );
        }
        assert!(!m.to_string().contains("idx-pw"));
    }
    assert!(!format!("{s:?}").contains("idx-pw"));
    let secret = compiler_secret_manifest(
        "cloacina-tenant-public",
        URL,
        &BuildKeys {
            builder: None,
            authors: String::new(),
        },
    );
    assert_eq!(secret["stringData"][COMPILER_SECRET_INDEX_KEY], "");
    assert!(!secret.to_string().contains("idx-pw"));
}

// -- the fetch container (CLOACINA-T-1484) ---------------------------------

fn mounts_named(container: &serde_json::Value) -> Vec<(String, String)> {
    container["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap().to_string(),
                v["mountPath"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect()
}

/// Checks the arguments of the fetch container of a build job `m` for `run`.
/// They have the build or the maintenance flag, and the fetch flags and
/// folders. They have one `--package-sources` folder for each Secret in
/// `sources`.
fn assert_fetch_args(
    fetch_args: &[String],
    run: &BuildRun,
    m: &serde_json::Value,
    sources: &[&str],
) {
    match run {
        BuildRun::Package { .. } => assert_eq!(pair(fetch_args, "--build-id"), ID),
        BuildRun::Maintenance { .. } => {
            assert!(fetch_args.contains(&"--maintenance".to_string()));
            assert!(args_of(m).contains(&"--maintenance".to_string()));
        }
    }
    assert!(fetch_args.contains(&"--fetch-only".to_string()));
    assert_eq!(pair(fetch_args, "--fetch-dir"), "/var/cloacina/home/fetch");
    assert_eq!(
        pair(fetch_args, "--fetch-private-dir"),
        "/var/cloacina/fetch-private"
    );
    let given: Vec<&String> = fetch_args
        .iter()
        .enumerate()
        .filter(|(i, _)| *i > 0 && fetch_args[i - 1] == "--package-sources")
        .map(|(_, a)| a)
        .collect();
    let expected: Vec<String> = sources
        .iter()
        .map(|s| format!("/var/cloacina/package-sources/{s}"))
        .collect();
    assert_eq!(given, expected.iter().collect::<Vec<_>>());
}

/// Checks that the build container of a build job has no Secret of the
/// package sources in `sources` and no private fetch folder. It also has no
/// key of them, no index URL and no fetch flag.
fn assert_build_container_has_no_sources(build: &serde_json::Value, sources: &[&str]) {
    let build_mounts = mounts_named(build);
    for name in sources.iter().chain(&["fetch-private"]) {
        assert!(
            !build_mounts.iter().any(|(n, _)| n == name),
            "the build container mounts {name}"
        );
    }
    let build_text = build.to_string();
    for word in [
        "cloacina-package-sources",
        "fetch-private",
        "CLOACINA_COMPILER_PYTHON_INDEX_URL",
        "--fetch-only",
        "--package-sources",
    ] {
        assert!(!build_text.contains(word), "the build container has {word}");
    }
}

// -- the builder key (CLOACINA-T-1779) and the author keys (CLOACINA-T-1781) --

/// The Secret in the namespace of a tenant holds the key of that tenant only.
/// The Job names the Secret: no key is in the Job, and the fetch container
/// does not get it.
#[tokio::test]
async fn a_build_job_gets_the_builder_key_of_its_own_tenant_only() {
    let ops = Arc::new(FakeKube::default());
    let credentials = Arc::new(FakeCredentials::default());
    let acme = credentials.new_builder_key("acme");
    let beta = credentials.new_builder_key("beta");
    let b = builds_with(ops.clone(), settings(), credentials);
    for tenant in ["acme", "beta"] {
        b.start(&start(tenant, package(), true)).await.unwrap();
    }

    let applied = ops.applied.lock().unwrap().clone();
    for (namespace, own, other) in [
        ("cloacina-tenant-acme", &acme, &beta),
        ("cloacina-tenant-beta", &beta, &acme),
    ] {
        let of_tenant: Vec<_> = applied.iter().filter(|a| a.1 == namespace).collect();
        let secret = of_tenant
            .iter()
            .find(|a| a.2 == COMPILER_SECRET_NAME)
            .unwrap();
        assert_eq!(
            secret.3["stringData"][COMPILER_SECRET_BUILDER_KEY],
            own.as_str()
        );
        for object in of_tenant {
            assert!(!object.3.to_string().contains(other.as_str()));
        }
    }
    let jobs = ops.created.lock().unwrap().clone();
    assert_eq!(jobs.len(), 2);
    for job in jobs {
        let text = job.to_string();
        assert!(!text.contains(&acme) && !text.contains(&beta));
        let pod = &job["spec"]["template"]["spec"];
        let env = pod["containers"][0]["env"].as_array().unwrap();
        let key = env.iter().find(|e| e["name"] == BUILDER_KEY_ENV).unwrap();
        assert_eq!(
            key["valueFrom"]["secretKeyRef"],
            serde_json::json!({ "name": COMPILER_SECRET_NAME, "key": COMPILER_SECRET_BUILDER_KEY })
        );
        assert!(!pod["initContainers"].to_string().contains(BUILDER_KEY_ENV));
    }
}

/// The fetch runs `cargo` and `uv` on the files of the package, so it gets the
/// author keys too. Each tenant gets its own.
#[tokio::test]
async fn the_fetch_and_the_build_get_the_author_keys_of_the_tenant() {
    let ops = Arc::new(FakeKube::default());
    let b = builds_with(ops.clone(), settings(), Arc::default());
    b.start(&start("acme", package(), true)).await.unwrap();

    let applied = ops.applied.lock().unwrap().clone();
    let secret = applied.iter().find(|a| a.2 == COMPILER_SECRET_NAME);
    assert_eq!(
        secret.unwrap().3["stringData"][COMPILER_SECRET_AUTHOR_TRUST],
        authors_of("acme", 0)
    );
    let job = ops.created.lock().unwrap()[0].clone();
    let pod = &job["spec"]["template"]["spec"];
    for container in [&pod["initContainers"][0], &pod["containers"][0]] {
        let env = container["env"].as_array().unwrap();
        let trust = env.iter().find(|e| e["name"] == AUTHOR_TRUST_ENV).unwrap();
        assert_eq!(
            trust["valueFrom"]["secretKeyRef"],
            serde_json::json!({ "name": COMPILER_SECRET_NAME, "key": COMPILER_SECRET_AUTHOR_TRUST })
        );
    }
}

/// A build that starts next to a live build of the tenant gets the keys of now,
/// and the live build keeps its database URL. A server that has no key clears
/// the one in the Secret.
#[tokio::test]
async fn changed_keys_reach_the_next_build() {
    let ops = Arc::new(FakeKube::default());
    let credentials = Arc::new(FakeCredentials::default());
    credentials.new_builder_key("acme");
    let b = builds_with(ops.clone(), settings(), credentials.clone());
    b.start(&start("acme", package(), true)).await.unwrap();
    let url = ops.secret.lock().unwrap().clone();

    let new = credentials.new_builder_key("acme");
    credentials.authors.fetch_add(1, Ordering::SeqCst);
    b.start(&start("acme", package(), false)).await.unwrap();
    let last = || ops.patches.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        last(),
        serde_json::json!({ "stringData": {
            COMPILER_SECRET_BUILDER_KEY: new,
            COMPILER_SECRET_AUTHOR_TRUST: authors_of("acme", 1),
        } })
    );

    credentials.builder_keys.lock().unwrap().clear();
    b.start(&start("acme", package(), false)).await.unwrap();
    assert_eq!(last()["stringData"][COMPILER_SECRET_BUILDER_KEY], "");
    assert_eq!(*ops.secret.lock().unwrap(), url);
}

/// On Docker, the container of a build has the key of its tenant in its
/// environment and not in its arguments.
#[tokio::test]
async fn a_build_container_gets_the_keys_of_its_own_tenant_only() {
    let ops = Arc::new(FakeDocker::default());
    let (d, credentials) = docker(ops.clone(), settings());
    let keys = [
        Some(credentials.new_builder_key("acme")),
        Some(credentials.new_builder_key("beta")),
        None,
    ];
    for tenant in ["acme", "beta", "gamma"] {
        d.start(&start(tenant, package(), true)).await.unwrap();
    }
    let started = ops.started.lock().unwrap();
    for (container, own) in started.iter().zip(&keys) {
        let given: Vec<&str> = container
            .env
            .iter()
            .filter_map(|e| e.strip_prefix(&format!("{BUILDER_KEY_ENV}=")))
            .collect();
        assert_eq!(given, own.iter().map(String::as_str).collect::<Vec<_>>());
        let authors = authors_of(&container.tenant_id, 0);
        let trust = format!("{AUTHOR_TRUST_ENV}={authors}");
        assert_eq!(container.env.iter().filter(|e| **e == trust).count(), 1);
        for key in keys.iter().flatten() {
            assert!(!container.args.iter().any(|a| a.contains(key.as_str())));
        }
    }
}

/// REQ-006: the init container `fetch` mounts the package sources
/// Secrets (both optional, the operator's first) and a private folder in
/// memory. The build container runs the code of the package. It mounts
/// neither and reads no key of them. The credentials are not in its
/// environment and not on its file system. The two share the home, where
/// the hand-off is, and the caches. A maintenance build gets the same
/// two containers (CLOACINA-T-1496).
#[test]
fn the_fetch_container_gets_the_sources_and_the_build_container_none() {
    const SOURCES: [&str; 2] = [
        "cloacina-package-sources-operator",
        "cloacina-package-sources",
    ];
    let cases = [
        settings(),
        CompilerSettings {
            cache: BuildCacheSettings {
                kind: CacheKind::None,
                ..BuildCacheSettings::default()
            },
            ..settings()
        },
        sccache_settings_of(SCCACHE_KEYS),
    ]
    .into_iter()
    .flat_map(|s| {
        [
            package(),
            BuildRun::Maintenance {
                limits: vec![BuildLimits::default()],
            },
        ]
        .map(|run| (s.clone(), run))
    });
    for (s, run) in cases {
        let m = build_job_manifest(
            "cloacina-tenant-acme",
            "acme",
            &run,
            &s,
            &s.default_build_resources(),
        );
        let pod = &m["spec"]["template"]["spec"];
        let fetch = &pod["initContainers"][0];
        let build = &pod["containers"][0];
        assert_eq!(pod["initContainers"].as_array().unwrap().len(), 1);
        assert_eq!(fetch["name"], FETCH_CONTAINER_NAME);
        assert_eq!(fetch["image"], build["image"]);
        assert_eq!(fetch["securityContext"], build["securityContext"]);
        assert_eq!(fetch["resources"], build["resources"]);

        assert_fetch_args(&strings(&fetch["args"]), &run, &m, &SOURCES);

        let fetch_mounts = mounts_named(fetch);
        for name in SOURCES.iter().chain(&["fetch-private"]) {
            assert!(
                fetch_mounts.iter().any(|(n, _)| n == name),
                "the fetch container mounts {name}"
            );
        }
        // Both share the home and the caches of the build.
        for mount in mounts_named(build) {
            assert!(fetch_mounts.contains(&mount), "{mount:?}");
        }

        assert_build_container_has_no_sources(build, &SOURCES);
        assert_eq!(
            pair(&args_of(&m), "--fetch-dir"),
            "/var/cloacina/home/fetch"
        );

        // The fetch builds nothing: no build cache key.
        let fetch_env = fetch["env"].to_string();
        for name in ["AWS_", "SCCACHE_", "RUSTC_WRAPPER"] {
            assert!(!fetch_env.contains(name), "the fetch container has {name}");
        }

        let volumes = pod["volumes"].as_array().unwrap();
        for secret in SOURCES {
            let v = volumes.iter().find(|v| v["name"] == secret).unwrap();
            assert_eq!(
                v["secret"],
                serde_json::json!({ "secretName": secret, "optional": true, "defaultMode": 0o440 })
            );
        }
        let private = volumes
            .iter()
            .find(|v| v["name"] == "fetch-private")
            .unwrap();
        assert_eq!(private["emptyDir"]["medium"], "Memory");
    }
    assert!(FETCH_DIR.starts_with(HOME_DIR));
}

/// An unhardened pod (a development image) has no fetch container and no
/// package sources, for a package build and a maintenance build
/// (CLOACINA-T-1484, CLOACINA-T-1496).
#[test]
fn unhardened_jobs_have_no_fetch_container() {
    let mut s = settings();
    s.hardened = false;
    for run in [package(), BuildRun::Maintenance { limits: vec![] }] {
        let m = build_job_manifest("ns", "acme", &run, &s, &s.default_build_resources());
        assert!(
            m["spec"]["template"]["spec"]
                .get("initContainers")
                .is_none()
        );
        assert!(!m.to_string().contains("package-sources"));
        assert!(!m.to_string().contains("--fetch-dir"));
    }
}

#[test]
fn with_no_python_settings_the_build_keeps_its_defaults() {
    let names: Vec<String> = env_of(&job(&settings()))
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect();
    let python: Vec<&String> = names
        .iter()
        .filter(|n| n.starts_with("CLOACINA_COMPILER_PYTHON_"))
        .collect();
    assert_eq!(python, ["CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR"]);
    let mut s = settings();
    s.hardened = false;
    assert!(
        !s.plain_env(false)
            .iter()
            .any(|(k, _)| k.starts_with("CLOACINA_COMPILER_PYTHON_"))
    );
    let mut s = python_settings();
    s.python.offline = true;
    s.python.uv_cache_dir = Some("/var/cloacina/home/uv".to_string());
    let env = s.plain_env(true);
    assert!(env.contains(&(
        "CLOACINA_COMPILER_PYTHON_OFFLINE".to_string(),
        "true".to_string()
    )));
    assert!(env.contains(&(
        "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR".to_string(),
        "/var/cloacina/home/uv".to_string()
    )));
}

/// CLOACINA-T-1117, CLOACINA-T-1188: the compiler images hold `uv` and a
/// Python interpreter, with one uv version.
#[test]
fn the_compiler_image_holds_uv_and_python() {
    let images = [
        (
            "deploy/docker/compiler.Dockerfile",
            include_str!("../../../../../deploy/docker/compiler.Dockerfile"),
        ),
        (
            "docker/Dockerfile.compiler",
            include_str!("../../../../../docker/Dockerfile.compiler"),
        ),
    ];
    let mut uv_versions = Vec::new();
    for (path, dockerfile) in images {
        let lines: Vec<&str> = dockerfile.lines().map(str::trim).collect();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("COPY --from=uv /uv /usr/local/bin/uv")),
            "{path} does not copy uv"
        );
        assert!(
            lines.contains(&"python3 \\"),
            "{path} does not install python3"
        );
        // CLOACINA-T-1484: cargo fetches git dependencies with the git
        // program (`git-fetch-with-cli`), and git over SSH needs ssh.
        for package in ["git \\", "openssh-client \\"] {
            assert!(
                lines.contains(&package),
                "{path} does not install {package}"
            );
        }
        uv_versions.push(
            lines
                .iter()
                .find_map(|l| l.strip_prefix("ARG UV_VERSION="))
                .unwrap_or_else(|| panic!("{path} has no ARG UV_VERSION"))
                .to_string(),
        );
    }
    assert_eq!(uv_versions[0], uv_versions[1]);
}

/// CLOACINA-T-1411: both compiler images install one pinned sccache release,
/// check it by its SHA-256, and run it.
#[test]
fn the_compiler_images_hold_one_pinned_sccache() {
    let images = [
        include_str!("../../../../../deploy/docker/compiler.Dockerfile"),
        include_str!("../../../../../docker/Dockerfile.compiler"),
    ];
    let arg = |dockerfile: &str, name: &str| -> String {
        dockerfile
            .lines()
            .map(str::trim)
            .find_map(|l| l.strip_prefix(&format!("ARG {name}=")))
            .unwrap_or_else(|| panic!("no ARG {name}"))
            .to_string()
    };
    for name in [
        "SCCACHE_VERSION",
        "SCCACHE_SHA256_AMD64",
        "SCCACHE_SHA256_ARM64",
    ] {
        let values: Vec<String> = images.iter().map(|d| arg(d, name)).collect();
        assert!(!values[0].is_empty(), "{name}");
        assert_eq!(values[0], values[1], "{name}");
    }
    for dockerfile in images {
        assert!(dockerfile.contains("sha256sum -c"));
        assert!(
            dockerfile
                .contains("COPY --from=sccache /usr/local/bin/sccache /usr/local/bin/sccache")
        );
        assert!(dockerfile.contains("sccache --version"));
    }
}

// -- the NetworkPolicy ----------------------------------------------------

/// The policy selects the build pods by the label of the pods of the Job.
#[test]
fn the_default_policy_selects_the_build_pods_and_allows_dns_the_database_and_443() {
    let m = compiler_network_policy_manifest("cloacina-tenant-acme", "kube-system", &settings());
    let spec = &m["spec"];
    let selector = &spec["podSelector"]["matchLabels"];
    let pod_labels = &job(&settings())["spec"]["template"]["metadata"]["labels"];
    for (k, v) in selector.as_object().unwrap() {
        assert_eq!(&pod_labels[k], v, "the build pod has {k}={v}");
    }
    assert_eq!(spec["ingress"], serde_json::json!([]));
    let egress = spec["egress"].as_array().unwrap();
    assert_eq!(egress.len(), 3);
    assert_eq!(egress[0]["ports"][0]["port"], 53);
    assert_eq!(
        egress[1]["ports"],
        serde_json::json!([{ "protocol": "TCP", "port": 6432 }])
    );
    let block = &egress[2]["to"][0]["ipBlock"];
    assert_eq!(block["cidr"], "0.0.0.0/0");
    assert!(
        block["except"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "10.0.0.0/8")
    );
}

#[test]
fn the_policy_follows_the_egress_settings() {
    let mut s = settings();
    s.crate_egress = CrateEgress::None;
    s.database_cidrs = vec!["10.1.2.3/32".to_string()];
    s.egress_cidrs = vec!["10.9.0.0/24".to_string(), "203.0.113.7/32".to_string()];
    let m = compiler_network_policy_manifest("ns", "kube-system", &s);
    let egress = m["spec"]["egress"].as_array().unwrap();
    assert_eq!(egress.len(), 3);
    assert_eq!(egress[1]["to"][0]["ipBlock"]["cidr"], "10.1.2.3/32");
    assert_eq!(egress[2]["to"][1]["ipBlock"]["cidr"], "203.0.113.7/32");
    assert!(!m.to_string().contains("0.0.0.0/0"));
    s.crate_egress = CrateEgress::All;
    s.egress_cidrs.clear();
    let m = compiler_network_policy_manifest("ns", "kube-system", &s);
    assert_eq!(m["spec"]["egress"][2], serde_json::json!({}));
}

// -- KubeBuilds -----------------------------------------------------------

/// A start makes the namespace, the Secret with a new password, the policy
/// and the claim, then the Job. A start while a build of the tenant runs
/// keeps the password.
#[tokio::test]
async fn a_start_writes_the_secret_only_when_the_tenant_has_no_live_build() {
    let ops = Arc::new(FakeKube::default());
    let credentials = Arc::new(FakeCredentials::default());
    let b = builds_with(ops.clone(), settings(), credentials.clone());

    b.start(&start("acme", package(), true)).await.unwrap();
    assert_eq!(
        ops.applied_kinds(),
        vec![
            // CLOACINA-T-1483: the package sources, then the database URL.
            KubeKind::Secret,
            KubeKind::Secret,
            KubeKind::NetworkPolicy
        ]
    );
    assert_eq!(*ops.claims_made.lock().unwrap(), 1);
    assert_eq!(ops.created.lock().unwrap().len(), 1);
    let url = ops.secret.lock().unwrap().clone().unwrap();
    assert!(url.contains("buildpw1"), "{url}");
    assert!(!url.contains("s3cret"));

    b.start(&start(
        "acme",
        BuildRun::Maintenance { limits: vec![] },
        false,
    ))
    .await
    .unwrap();
    assert_eq!(credentials.issued.lock().unwrap().len(), 1);
    let secrets_named = |name: &str| {
        ops.applied
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.0 == KubeKind::Secret && a.2 == name)
            .count()
    };
    assert_eq!(secrets_named(COMPILER_SECRET_NAME), 1);
    // The package sources are written before each build.
    assert_eq!(
        secrets_named(crate::package_sources::PACKAGE_SOURCES_SECRET_NAME),
        2
    );
    assert_eq!(
        *ops.claims_made.lock().unwrap(),
        1,
        "the claim is made once"
    );
    assert_eq!(ops.created.lock().unwrap().len(), 2);

    // With cache `none`, no claim.
    let ops = Arc::new(FakeKube::default());
    let mut s = settings();
    s.cache.kind = CacheKind::None;
    builds(ops.clone(), s)
        .start(&start("acme", package(), true))
        .await
        .unwrap();
    assert!(ops.claims.lock().unwrap().is_empty());
}

/// CLOACINA-T-1769: two servers with two databases and the same tenant in one
/// cluster. The second server does not see, delete or start a build in the
/// namespace of the first one.
#[tokio::test]
async fn a_second_deployment_leaves_the_builds_of_the_first_alone() {
    let ops = Arc::new(FakeKube::default());
    let cluster = Arc::new(FakeCluster::default());
    let server = |deployment: &str| {
        KubeBuilds::new(
            ops.clone(),
            settings(),
            true,
            "kube-system".to_string(),
            Arc::new(FakeCredentials::default()),
            Arc::new(FakeSources::default()),
            namespaces_of(&cluster, deployment),
        )
    };
    let (first, second) = (server("1-1"), server("2-2"));
    first
        .start(&start("public", package(), true))
        .await
        .unwrap();
    let applied = ops.applied.lock().unwrap().len();

    assert!(second.list().await.unwrap().is_empty());
    let refused = second.start(&start("public", package(), true)).await;
    assert!(
        matches!(refused, Err(ActuatorError::NamespaceTaken(_))),
        "{refused:?}"
    );
    second.remove("public").await.unwrap();
    second.remove_old("public").await.unwrap();

    assert_eq!(ops.applied.lock().unwrap().len(), applied);
    assert!(ops.deleted.lock().unwrap().is_empty());
    assert!(ops.deleted_jobs.lock().unwrap().is_empty());
    assert!(ops.patches.lock().unwrap().is_empty());
    assert_eq!(*ops.claim_deletes.lock().unwrap(), 0);
    assert_eq!(first.list().await.unwrap().len(), 1);
}

/// CLOACINA-T-1769: a build of a server of version 0.15.0 runs during the
/// upgrade, and its tenant has no agents. The new server still sees it.
#[tokio::test]
async fn an_upgrade_keeps_a_running_build() {
    let id: Uuid = ID.parse().unwrap();
    let ops = Arc::new(FakeKube::default());
    ops.job("acme", ID, JobStatus::Active);
    for (packages, seen) in [([id].into(), 1), (Default::default(), 0)] {
        let cluster = FakeCluster::with_unlabelled(&tenant_namespace("acme"), None, vec![id]);
        let records = FakeRecords {
            packages,
            ..Default::default()
        };
        let own = TenantNamespaces::new(
            DEFAULT_NAMESPACE_PREFIX,
            "1-1",
            Arc::new(cluster),
            Arc::new(records),
        );
        let b = KubeBuilds::new(
            ops.clone(),
            settings(),
            true,
            "kube-system".to_string(),
            Arc::new(FakeCredentials::default()),
            Arc::new(FakeSources::default()),
            Arc::new(own),
        );
        assert_eq!(b.list().await.unwrap().len(), seen);
    }
}

#[tokio::test]
async fn the_policy_is_not_written_when_fleet_policies_are_off() {
    let ops = Arc::new(FakeKube::default());
    KubeBuilds::new(
        ops.clone(),
        settings(),
        false,
        "kube-system".to_string(),
        Arc::new(FakeCredentials::default()),
        Arc::new(FakeSources::default()),
        namespaces(),
    )
    .start(&start("acme", package(), true))
    .await
    .unwrap();
    assert!(!ops.applied_kinds().contains(&KubeKind::NetworkPolicy));
}

#[tokio::test]
async fn a_failed_password_issue_starts_nothing() {
    struct Refusing;
    #[async_trait]
    impl BuildCredentials for Refusing {
        async fn issue(
            &self,
            _tenant_id: &str,
        ) -> Result<cloacina::database::BuildCredential, ActuatorError> {
            Err(ActuatorError::Substrate("no admin".to_string()))
        }

        async fn keys(&self, _tenant_id: &str) -> Result<BuildKeys, ActuatorError> {
            unreachable!("the password comes first")
        }
    }
    let ops = Arc::new(FakeKube::default());
    let b = KubeBuilds::new(
        ops.clone(),
        settings(),
        true,
        "kube-system".to_string(),
        Arc::new(Refusing),
        Arc::new(FakeSources::default()),
        namespaces(),
    );
    assert!(b.start(&start("acme", package(), true)).await.is_err());
    assert!(ops.created.lock().unwrap().is_empty());
    assert!(ops.secret.lock().unwrap().is_none());
}

/// CLOACINA-T-1483: the Secret of the package sources holds the tenant's
/// own sources, in the tenant's namespace. Another tenant gets its own
/// Secret, without them.
#[tokio::test]
async fn a_start_writes_the_tenants_own_package_sources() {
    use crate::package_sources::{
        KEY_CARGO_CREDENTIALS, KEY_GIT_CREDENTIALS, PACKAGE_SOURCES_SECRET_NAME, PackageSource,
        SourceCredential, SourceSettings,
    };
    use base64::Engine as _;
    let token = "acme-registry-token";
    let mut sources = FakeSources::default();
    sources.by_tenant.insert(
        "acme".to_string(),
        vec![PackageSource {
            name: "corp-reg".to_string(),
            kind: cloacina_api_types::PackageSourceKind::CargoRegistry,
            settings: SourceSettings {
                url: Some("sparse+https://cargo.example.com/index/".to_string()),
                ..Default::default()
            },
            credential: SourceCredential {
                token: Some(token.to_string()),
                ..Default::default()
            },
        }],
    );
    let ops = Arc::new(FakeKube::default());
    let b = KubeBuilds::new(
        ops.clone(),
        settings(),
        true,
        "kube-system".to_string(),
        Arc::new(FakeCredentials::default()),
        Arc::new(sources),
        namespaces(),
    );
    b.start(&start("acme", package(), true)).await.unwrap();
    b.start(&start("beta", package(), true)).await.unwrap();

    let applied = ops.applied.lock().unwrap().clone();
    let secret_of = |namespace: &str| {
        applied
            .iter()
            .find(|a| a.2 == PACKAGE_SOURCES_SECRET_NAME && a.1 == namespace)
            .map(|a| a.3.clone())
            .expect(namespace)
    };
    let decode = |m: &serde_json::Value, key: &str| {
        let raw = m["data"][key].as_str().unwrap();
        String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(raw)
                .unwrap(),
        )
        .unwrap()
    };
    let acme = secret_of("cloacina-tenant-acme");
    assert!(decode(&acme, KEY_CARGO_CREDENTIALS).contains(token));
    assert_eq!(decode(&acme, KEY_GIT_CREDENTIALS), "");
    let beta = secret_of("cloacina-tenant-beta");
    assert_eq!(decode(&beta, KEY_CARGO_CREDENTIALS), "");
    // The Job's spec holds no credential.
    for job in ops.created.lock().unwrap().iter() {
        assert!(!job.to_string().contains(token));
    }
}

/// CLOACINA-T-1483: sources that do not read start no build, and the
/// error names no credential.
#[tokio::test]
async fn package_sources_that_do_not_read_start_nothing() {
    let ops = Arc::new(FakeKube::default());
    let b = KubeBuilds::new(
        ops.clone(),
        settings(),
        true,
        "kube-system".to_string(),
        Arc::new(FakeCredentials::default()),
        Arc::new(FakeSources {
            fail: true,
            ..Default::default()
        }),
        namespaces(),
    );
    let err = b.start(&start("acme", package(), true)).await.unwrap_err();
    assert!(err.to_string().contains("corp-git"), "{err}");
    assert!(ops.created.lock().unwrap().is_empty());
    assert!(ops.secret.lock().unwrap().is_none());
}

/// The ends of the Jobs: running, succeeded, OOMKilled, past the deadline, a
/// failure with no pod, and a maintenance Job.
#[tokio::test]
async fn the_list_reads_the_end_of_each_job() {
    let ops = Arc::new(FakeKube::default());
    let ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
    ops.job("acme", &ids[0].to_string(), JobStatus::Active);
    ops.job("acme", &ids[1].to_string(), JobStatus::Complete);
    let oom = ids[2].to_string();
    ops.job(
        "acme",
        &oom,
        JobStatus::Failed {
            reason: Some("PodFailurePolicy".to_string()),
        },
    );
    ops.pod_ends.lock().unwrap().insert(
        format!("{BUILD_JOB_PREFIX}{oom}"),
        PodEnd {
            reason: Some("OOMKilled".to_string()),
            exit_code: Some(137),
        },
    );
    ops.job(
        "beta",
        &ids[3].to_string(),
        JobStatus::Failed {
            reason: Some("DeadlineExceeded".to_string()),
        },
    );
    ops.job(
        "beta",
        &ids[4].to_string(),
        JobStatus::Failed {
            reason: Some("BackoffLimitExceeded".to_string()),
        },
    );
    ops.job("beta", MAINTENANCE, JobStatus::Active);
    ops.job("beta", "not-a-uuid", JobStatus::Active);

    let list = builds(ops, settings()).list().await.unwrap();
    assert_eq!(list.len(), 6, "the Job with a bad label is left out");
    let state = |i: usize| list[i].state.clone();
    assert_eq!(state(0), BuildState::Running);
    assert_eq!(list[0].package_id, Some(ids[0]));
    assert_eq!(list[0].tenant_id, "acme");
    assert_eq!(state(1), BuildState::Succeeded);
    assert_eq!(
        state(2),
        BuildState::Failed {
            kind: FailureKind::Oom,
            detail: "OOMKilled (exit 137), memory limit 6Gi".to_string()
        }
    );
    assert_eq!(
        state(3),
        BuildState::Failed {
            kind: FailureKind::Deadline,
            detail: "DeadlineExceeded: the Job ran longer than 1020 s".to_string()
        }
    );
    assert_eq!(
        state(4),
        BuildState::Failed {
            kind: FailureKind::Exit,
            detail: "BackoffLimitExceeded".to_string()
        }
    );
    assert_eq!(list[5].package_id, None);
    assert!(list[5].is_running());
}

// -- build limits per package (CLOACINA-T-1485) ---------------------------

fn declared(cpu: &str, memory: &str, timeout_s: u64) -> BuildLimits {
    BuildLimits {
        cpu_request: Some(cpu.to_string()),
        cpu_limit: Some(cpu.to_string()),
        memory_limit: Some(memory.to_string()),
        timeout_s: Some(timeout_s),
        ..BuildLimits::default()
    }
}

fn package_with(limits: BuildLimits) -> BuildRun {
    BuildRun::Package {
        id: ID.parse().unwrap(),
        name: "acme_etl".to_string(),
        limits,
    }
}

fn capped() -> CompilerSettings {
    let mut s = settings();
    s.build_caps = BuildLimits {
        cpu_request: Some("8".to_string()),
        cpu_limit: Some("8".to_string()),
        memory_request: Some("16Gi".to_string()),
        memory_limit: Some("16Gi".to_string()),
        timeout_s: Some(3600),
    };
    s
}

/// A package with no build section gets the defaults as they are: the
/// same resources, no `--build-timeout-s`, the same address space limit.
#[test]
fn a_package_with_no_build_section_builds_as_before() {
    let s = capped();
    let build = s.build_resources(&BuildLimits::default()).unwrap();
    assert_eq!(build, s.default_build_resources());
    assert_eq!(build.timeout_s, None);
    assert_eq!(build.rlimit_mem, "8G");
    // So with a cap below a default: a package that declares nothing
    // never meets the cap.
    let mut low = settings();
    low.build_caps.cpu_limit = Some("1".to_string());
    assert_eq!(
        low.build_resources(&BuildLimits::default()).unwrap(),
        low.default_build_resources()
    );
}

/// A maintenance build gets the largest value of the defaults and of each
/// package it may rebuild. A package over a cap adds nothing.
#[test]
fn a_maintenance_build_gets_the_largest_values_of_its_packages() {
    let s = capped();
    assert_eq!(
        s.maintenance_build_resources(&[]),
        s.default_build_resources()
    );
    let over_cap = declared("16", "64Gi", 7200);
    let build = s.maintenance_build_resources(&[
        declared("4", "4Gi", 900),
        declared("1", "12Gi", 1800),
        over_cap,
    ]);
    assert_eq!(build.resources.cpu_request, "4");
    assert_eq!(build.resources.cpu_limit, "4");
    assert_eq!(build.resources.memory_request, "4Gi");
    assert_eq!(build.resources.memory_limit, "12Gi");
    assert_eq!(build.rlimit_mem, "16384M");
    assert_eq!(build.timeout_s, Some(1800));
}

/// The Job of a package that declares its limits: its resources, its
/// `CARGO_BUILD_JOBS`, its address space limit and its deadline.
#[test]
fn the_job_uses_the_values_the_package_declares() {
    let s = capped();
    let build = s.build_resources(&declared("4", "12Gi", 1800)).unwrap();
    let m = build_job_manifest("ns", "acme", &package(), &s, &build);
    let container = &m["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(
        container["resources"],
        serde_json::json!({
            "requests": { "cpu": "4", "memory": "4Gi" },
            "limits": { "cpu": "4", "memory": "12Gi" },
        })
    );
    assert_eq!(env_value(&m, "CARGO_BUILD_JOBS"), "4");
    let args = args_of(&m);
    // 12Gi at the default ratio of 8G to 6Gi.
    assert_eq!(pair(&args, "--build-rlimit-mem"), "16384M");
    assert_eq!(pair(&args, "--build-timeout-s"), "1800");
    assert_eq!(m["spec"]["activeDeadlineSeconds"], 1800 + 420);

    // A CPU limit of 2.5 gives 3 jobs; a package that declares only its
    // CPU keeps the default address space limit and timeout.
    let only_cpu = BuildLimits {
        cpu_limit: Some("2500m".to_string()),
        ..BuildLimits::default()
    };
    let build = s.build_resources(&only_cpu).unwrap();
    let m = build_job_manifest("ns", "acme", &package(), &s, &build);
    assert_eq!(env_value(&m, "CARGO_BUILD_JOBS"), "3");
    assert_eq!(pair(&args_of(&m), "--build-rlimit-mem"), "8G");
    assert!(!args_of(&m).iter().any(|a| a == "--build-timeout-s"));
}

#[test]
fn the_address_space_limit_follows_the_memory_limit_at_the_operator_ratio() {
    assert_eq!(scaled_rlimit_mem("8G", "6Gi", "6Gi").unwrap(), "8192M");
    assert_eq!(scaled_rlimit_mem("8G", "6Gi", "3Gi").unwrap(), "4096M");
    assert_eq!(scaled_rlimit_mem("12G", "12Gi", "1000M").unwrap(), "954M");
    // Past what `--build-rlimit-mem` can hold.
    assert!(scaled_rlimit_mem("16G", "1Mi", "7Ei").is_err());
}

/// The cap went down after the upload: the start refuses the build with
/// the cap, and makes nothing in the cluster.
#[tokio::test]
async fn a_build_over_the_cap_now_is_refused_before_anything_is_made() {
    let ops = Arc::new(FakeKube::default());
    let b = builds(ops.clone(), capped());
    b.start(&start(
        "acme",
        package_with(declared("4", "12Gi", 1800)),
        true,
    ))
    .await
    .unwrap();
    let created = ops.created.lock().unwrap().clone();
    assert_eq!(
        created[0]["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"],
        "12Gi"
    );

    let mut lower = capped();
    lower.build_caps.memory_limit = Some("8Gi".to_string());
    let ops = Arc::new(FakeKube::default());
    let b = builds(ops.clone(), lower);
    let err = b
        .start(&start(
            "acme",
            package_with(declared("4", "12Gi", 1800)),
            true,
        ))
        .await
        .unwrap_err();
    match err {
        ActuatorError::BuildRefused(reason) => {
            assert!(reason.contains("memory_limit = '12Gi'"), "{reason}");
            assert!(reason.contains("cap of '8Gi'"), "{reason}");
        }
        other => panic!("not refused: {other}"),
    }
    assert!(ops.created.lock().unwrap().is_empty());
    assert!(ops.applied.lock().unwrap().is_empty());
    assert!(ops.secret.lock().unwrap().is_none());
}

/// The end of a Job names its own memory limit and deadline.
#[tokio::test]
async fn a_failed_job_names_its_own_memory_limit_and_deadline() {
    let ops = Arc::new(FakeKube::default());
    let b = builds(ops.clone(), capped());
    b.start(&start(
        "acme",
        package_with(declared("4", "12Gi", 1800)),
        true,
    ))
    .await
    .unwrap();
    ops.jobs.lock().unwrap()[0].status = JobStatus::Failed {
        reason: Some("PodFailurePolicy".to_string()),
    };
    ops.pod_ends.lock().unwrap().insert(
        format!("{BUILD_JOB_PREFIX}{ID}"),
        PodEnd {
            reason: Some("OOMKilled".to_string()),
            exit_code: Some(137),
        },
    );
    assert_eq!(
        b.list().await.unwrap()[0].state,
        BuildState::Failed {
            kind: FailureKind::Oom,
            detail: "OOMKilled (exit 137), memory limit 12Gi".to_string()
        }
    );
    ops.jobs.lock().unwrap()[0].status = JobStatus::Failed {
        reason: Some("DeadlineExceeded".to_string()),
    };
    assert_eq!(
        b.list().await.unwrap()[0].state,
        BuildState::Failed {
            kind: FailureKind::Deadline,
            detail: "DeadlineExceeded: the Job ran longer than 2220 s".to_string()
        }
    );
}

#[test]
fn the_caps_are_read_and_a_default_above_its_cap_stops_the_start() {
    let s = CompilerSettings::from_lookup(
        URL,
        lookup(&[
            ("CLOACINA_TENANT_COMPILERS", "true"),
            ("CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST", "4"),
            ("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", "8"),
            ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST", "12Gi"),
            ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "16Gi"),
            ("CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S", "3600"),
        ]),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        s.build_caps,
        BuildLimits {
            cpu_request: Some("4".to_string()),
            cpu_limit: Some("8".to_string()),
            memory_request: Some("12Gi".to_string()),
            memory_limit: Some("16Gi".to_string()),
            timeout_s: Some(3600),
        }
    );
    let policy = s.build_policy().unwrap();
    assert_eq!(policy.cap().cpu_limit, "8");
    assert_eq!(policy.default_values().cpu_limit, "2");

    // No cap set: each cap is the default.
    let s = with("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "3")
        .unwrap()
        .unwrap();
    let policy = s.build_policy().unwrap();
    assert_eq!(policy.cap().cpu_limit, "3");
    assert_eq!(policy.cap().timeout_s, 600);

    for (key, value) in [
        ("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", "lots"),
        ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "16GB"),
        ("CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S", "0"),
        ("CLOACINA_TENANT_COMPILER_MEMORY_LIMIT", "6GB"),
        ("CLOACINA_TENANT_COMPILER_CPU_REQUEST", "one"),
    ] {
        let err = with(key, value).unwrap_err();
        assert!(err.starts_with(key), "{key}={value}: {err}");
    }
    // A cap below its default stops the start and names both.
    let err = with("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "4Gi").unwrap_err();
    assert!(
        err.contains("memory_limit '6Gi' is above its cap '4Gi'"),
        "{err}"
    );
}

#[tokio::test]
async fn a_delete_removes_the_job_and_the_upgrade_deletes_the_old_deployment() {
    let ops = Arc::new(FakeKube::default());
    ops.job("acme", ID, JobStatus::Complete);
    let b = builds(ops.clone(), settings());
    let listed = b.list().await.unwrap();
    b.delete(&listed[0]).await.unwrap();
    assert!(ops.jobs.lock().unwrap().is_empty());
    assert_eq!(
        ops.deleted_jobs.lock().unwrap()[0],
        (
            "cloacina-tenant-acme".to_string(),
            format!("cloacina-build-{ID}")
        )
    );

    b.remove_old("acme").await.unwrap();
    assert_eq!(
        ops.deleted.lock().unwrap()[0],
        (
            KubeKind::Deployment,
            "cloacina-tenant-acme".to_string(),
            "cloacina-compiler".to_string()
        )
    );
}

/// A tenant removal deletes its Jobs, its policy and its claim, and writes
/// empty values in its Secret. Another tenant keeps its Jobs. A second
/// removal succeeds.
#[tokio::test]
async fn a_removed_tenant_loses_its_jobs_policy_claim_and_database_url() {
    let ops = Arc::new(FakeKube::default());
    let b = builds(ops.clone(), python_settings_on_volume());
    b.start(&start("acme", package(), true)).await.unwrap();
    ops.job("beta", ID, JobStatus::Active);

    b.remove("acme").await.unwrap();
    let jobs = ops.jobs.lock().unwrap().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].tenant_id, "beta");
    assert!(ops.deleted.lock().unwrap().contains(&(
        KubeKind::NetworkPolicy,
        "cloacina-tenant-acme".to_string(),
        COMPILER_NAME.to_string()
    )));
    assert!(ops.claims.lock().unwrap().is_empty());
    // CLOACINA-T-1483: the package sources go too.
    assert!(
        ops.patches
            .lock()
            .unwrap()
            .contains(&crate::package_sources::empty_secret_patch())
    );
    let patch = ops.patches.lock().unwrap().last().cloned().unwrap();
    assert_eq!(patch["stringData"][COMPILER_SECRET_KEY], "");
    assert_eq!(patch["stringData"][COMPILER_SECRET_INDEX_KEY], "");
    assert_eq!(patch["stringData"][COMPILER_SECRET_BUILDER_KEY], "");
    assert_eq!(patch["stringData"][COMPILER_SECRET_AUTHOR_TRUST], "");
    assert!(!patch.to_string().contains("idx-pw"));
    assert_eq!(ops.secret.lock().unwrap().as_deref(), Some(""));

    b.remove("acme").await.unwrap();
    assert_eq!(*ops.claim_deletes.lock().unwrap(), 2);

    // A tenant that never had a build gets no Secret.
    let ops = Arc::new(FakeKube::default());
    builds(ops.clone(), settings())
        .remove("gamma")
        .await
        .unwrap();
    assert!(ops.secret.lock().unwrap().is_none());
    assert!(ops.applied.lock().unwrap().is_empty());
}

fn python_settings_on_volume() -> CompilerSettings {
    let mut s = python_settings();
    s.cache.kind = CacheKind::Volume;
    s
}

// -- the settings -------------------------------------------------------

fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    }
}

fn with(key: &'static str, value: &'static str) -> Result<Option<CompilerSettings>, String> {
    CompilerSettings::from_lookup(URL, move |k| {
        if k == "CLOACINA_TENANT_COMPILERS" {
            Some("true".to_string())
        } else if k == key {
            Some(value.to_string())
        } else {
            None
        }
    })
}

#[test]
fn builds_are_off_unless_switched_on() {
    assert!(
        CompilerSettings::from_lookup(URL, lookup(&[]))
            .unwrap()
            .is_none()
    );
    assert!(
        CompilerSettings::from_lookup(URL, lookup(&[("CLOACINA_TENANT_COMPILERS", "false")]))
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_defaults_are_sixteen_builds_the_volume_cache_and_the_job_resources() {
    let s = CompilerSettings::from_lookup(URL, lookup(&[("CLOACINA_TENANT_COMPILERS", "true")]))
        .unwrap()
        .unwrap();
    assert_eq!(s.database_url, URL);
    assert_eq!(s.max_builds, 16);
    assert_eq!(s.cache, BuildCacheSettings::default());
    assert_eq!(s.cache.kind, CacheKind::Volume);
    assert_eq!(s.cache.access_mode, CacheAccessMode::ReadWriteOnce);
    assert_eq!(s.build_rlimit_mem, "8G");
    assert_eq!(s.resources.cpu_request, "1");
    assert_eq!(s.resources.memory_request, "4Gi");
    assert_eq!(s.resources.cpu_limit, "2");
    assert_eq!(s.resources.memory_limit, "6Gi");
    assert_eq!(s.crate_egress, CrateEgress::Internet);
    assert!(s.hardened);
    assert_eq!(s.home_size, "4Gi");
    assert_eq!(
        s.python,
        TenantPythonSettings {
            cache_size: "4Gi".to_string(),
            ..TenantPythonSettings::default()
        }
    );
    assert!(
        !s.build_args("acme", &package(), true, &s.default_build_resources())
            .iter()
            .any(|a| a.starts_with("--cargo-flags"))
    );
}

#[test]
fn the_settings_are_read_from_the_environment() {
    let s = CompilerSettings::from_lookup(
        URL,
        lookup(&[
            ("CLOACINA_TENANT_COMPILERS", "true"),
            ("CLOACINA_TENANT_COMPILER_IMAGE", "registry.example/c:1"),
            (
                "CLOACINA_TENANT_COMPILER_DATABASE_URL",
                "postgres://builder@db/c",
            ),
            ("CLOACINA_TENANT_COMPILER_CARGO_FLAGS", "build  --lib"),
            ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "40"),
            ("CLOACINA_TENANT_COMPILER_CACHE", "none"),
            (
                "CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE",
                "ReadWriteMany",
            ),
            ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "1.5Ti"),
            (
                "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
                "fast-ssd",
            ),
            ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "12G"),
            ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "3500m"),
            ("CLOACINA_TENANT_COMPILER_EGRESS", "none"),
            (
                "CLOACINA_TENANT_COMPILER_EGRESS_CIDRS",
                "10.9.0.0/24, 203.0.113.7/32",
            ),
            ("CLOACINA_TENANT_COMPILER_HARDENED", "false"),
            ("CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S", "1200"),
            ("CLOACINA_TENANT_COMPILER_DEV_WORKSPACE", "/workspace"),
            (
                "CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS",
                "aarch64-linux, x86_64-linux,aarch64-linux",
            ),
            ("CLOACINA_TENANT_COMPILER_PYTHON_VERSION", "3.12"),
            ("CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE", "true"),
            ("CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR", "/cache/uv"),
        ]),
    )
    .unwrap()
    .unwrap();
    assert_eq!(s.image, "registry.example/c:1");
    assert_eq!(s.database_url, "postgres://builder@db/c");
    assert_eq!(s.cargo_flags, vec!["build", "--lib"]);
    assert_eq!(s.max_builds, 40);
    assert_eq!(
        s.cache,
        BuildCacheSettings {
            kind: CacheKind::None,
            size: "1.5Ti".to_string(),
            storage_class: Some("fast-ssd".to_string()),
            access_mode: CacheAccessMode::ReadWriteMany,
            sccache: None,
        }
    );
    assert_eq!(s.build_rlimit_mem, "12G");
    assert_eq!(s.resources.cpu_limit, "3500m");
    assert_eq!(s.crate_egress, CrateEgress::None);
    assert_eq!(s.egress_cidrs, vec!["10.9.0.0/24", "203.0.113.7/32"]);
    assert!(!s.hardened);
    assert_eq!(s.build_timeout_s, Some(1200));
    assert_eq!(s.python.platforms, vec!["aarch64-linux", "x86_64-linux"]);
    assert!(s.python.offline);
    assert_eq!(
        s.plain_env(false)[0],
        (
            "CLOACINA_COMPILER_DEV_WORKSPACE".to_string(),
            "/workspace".to_string()
        )
    );
}

#[test]
fn a_value_that_cannot_be_used_is_an_error_that_names_the_setting() {
    for (key, value) in [
        ("CLOACINA_TENANT_COMPILER_EGRESS", "open"),
        ("CLOACINA_TENANT_COMPILER_EGRESS_CIDRS", "10.0.0.0"),
        ("CLOACINA_TENANT_COMPILER_DATABASE_CIDRS", "10.0.0.0/40"),
        ("CLOACINA_TENANT_COMPILER_HARDENED", "maybe"),
        ("CLOACINA_TENANT_COMPILER_TARGET_DIR", "target"),
        ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "0"),
        ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "many"),
        ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "99999999999"),
        ("CLOACINA_TENANT_COMPILER_CACHE", "on"),
        ("CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE", "ReadOnlyMany"),
        ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "lots"),
        ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "0Gi"),
        ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "20GB"),
        (
            "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
            "Fast_SSD",
        ),
        ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "two"),
        ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "0"),
        ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "8Gi"),
        ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "0G"),
        ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "1.5G"),
        ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "17179869184G"),
        ("CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS", "riscv64-linux"),
        ("CLOACINA_TENANT_COMPILER_PYTHON_VERSION", "3.x"),
        ("CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR", "wheels"),
        ("CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR", "cache"),
        // Hardened and offline with no wheel folder.
        ("CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE", "true"),
    ] {
        let err = with(key, value).unwrap_err();
        assert!(err.starts_with(key), "{key}={value}: {err}");
    }
    for ok in ["8G", "6144M", "8589934592", "1k"] {
        assert!(build_size_bytes(ok).is_some(), "{ok}");
    }
    for ok in ["20Gi", "500M", "1", "0.5Ti", "100k"] {
        assert!(valid_storage_quantity(ok), "{ok}");
    }
    assert_eq!(cpus_rounded_up("2"), Some(2));
    assert_eq!(cpus_rounded_up("250m"), Some(1));
    assert_eq!(cpus_rounded_up("2.5"), Some(3));
    assert_eq!(cpus_rounded_up("0m"), None);
}

// -- one pin for each setting (CLOACINA-T-1445) ---------------------------

/// One setting of [`CompilerSettings::from_lookup`]. It gives the field
/// that the setting sets, as debug text, with no value and with a valid
/// value. It also gives the full error of an invalid value.
struct Pin {
    key: &'static str,
    field: fn(&CompilerSettings) -> String,
    default: &'static str,
    valid: &'static str,
    /// More settings that the valid value needs.
    context: &'static [(&'static str, &'static str)],
    read: &'static str,
    /// The invalid value and its full error. `None`: each value is valid.
    invalid: Option<(&'static str, &'static str)>,
}

/// The settings in the order the function reads them. Two rows read the
/// same key when a value can fail in two ways.
fn pins() -> Vec<Pin> {
    fn p(
        key: &'static str,
        field: fn(&CompilerSettings) -> String,
        default: &'static str,
        valid: &'static str,
        read: &'static str,
        invalid: Option<(&'static str, &'static str)>,
    ) -> Pin {
        Pin {
            key,
            field,
            default,
            valid,
            context: &[],
            read,
            invalid,
        }
    }
    vec![
        p(
            "CLOACINA_TENANT_COMPILER_DATABASE_URL",
            |s| s.database_url.clone(),
            URL,
            "postgres://builder@db/c",
            "postgres://builder@db/c",
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_IMAGE",
            |s| s.image.clone(),
            "cloacina-compiler:latest",
            "registry.example/c:1",
            "registry.example/c:1",
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CARGO_FLAGS",
            |s| format!("{:?}", s.cargo_flags),
            "[]",
            " build  --lib ",
            r#"["build", "--lib"]"#,
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_DEV_WORKSPACE",
            |s| format!("{:?}", s.dev_workspace),
            "None",
            "/workspace",
            r#"Some("/workspace")"#,
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH",
            |s| format!("{:?}", s.allow_local_paths),
            "[]",
            "/workspace/providers, /srv/crates",
            r#"["/workspace/providers", "/srv/crates"]"#,
            Some((
                "/srv,providers",
                "CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH: 'providers' is not an absolute path",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_VENDOR_DIR",
            |s| format!("{:?}", s.vendor_dir),
            "None",
            "/vendor",
            r#"Some("/vendor")"#,
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_TARGET_DIR",
            |s| s.target_dir.clone(),
            "/workspace/target",
            "/t",
            "/t",
            Some((
                "target",
                "CLOACINA_TENANT_COMPILER_TARGET_DIR: 'target' is not an absolute path",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S",
            |s| format!("{:?}", s.build_timeout_s),
            "None",
            " 1200 ",
            "Some(1200)",
            Some((
                "soon",
                "CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S: 'soon' is not a whole number",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM",
            |s| s.build_rlimit_mem.clone(),
            "8G",
            "12G",
            "12G",
            Some((
                "8Gi",
                "CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM: '8Gi' is not a size above zero: a whole number of bytes, or one with the suffix K, M or G",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_BUILDS",
            |s| s.max_builds.to_string(),
            "16",
            "40",
            "40",
            Some((
                "many",
                "CLOACINA_TENANT_COMPILER_MAX_BUILDS: 'many' is not a whole number",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_BUILDS",
            |s| s.max_builds.to_string(),
            "16",
            "4294967295",
            "4294967295",
            Some((
                "0",
                "CLOACINA_TENANT_COMPILER_MAX_BUILDS: '0' is not from 1 to 4294967295",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CPU_REQUEST",
            |s| s.resources.cpu_request.clone(),
            "1",
            "500m",
            "500m",
            Some((
                "one",
                "CLOACINA_TENANT_COMPILER_CPU_REQUEST: 'one' is not a valid quantity: it has no digits; a CPU quantity, for example 2 or 1500m",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MEMORY_REQUEST",
            |s| s.resources.memory_request.clone(),
            "4Gi",
            "2Gi",
            "2Gi",
            Some((
                "2GB",
                "CLOACINA_TENANT_COMPILER_MEMORY_REQUEST: '2GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CPU_LIMIT",
            |s| s.resources.cpu_limit.clone(),
            "2",
            "3500m",
            "3500m",
            Some((
                "two",
                "CLOACINA_TENANT_COMPILER_CPU_LIMIT: 'two' is not a valid quantity: it has no digits; a CPU quantity, for example 2 or 1500m",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MEMORY_LIMIT",
            |s| s.resources.memory_limit.clone(),
            "6Gi",
            "8Gi",
            "8Gi",
            Some((
                "6GB",
                "CLOACINA_TENANT_COMPILER_MEMORY_LIMIT: '6GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST",
            |s| format!("{:?}", s.build_caps.cpu_request),
            "None",
            "4",
            r#"Some("4")"#,
            Some((
                "lots",
                "CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST: 'lots' is not a valid quantity: it has no digits; a CPU quantity, for example 2 or 1500m",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT",
            |s| format!("{:?}", s.build_caps.cpu_limit),
            "None",
            "8",
            r#"Some("8")"#,
            Some((
                "0",
                "CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT: '0' is not a valid amount: it is zero; a CPU quantity, for example 2 or 1500m",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST",
            |s| format!("{:?}", s.build_caps.memory_request),
            "None",
            "12Gi",
            r#"Some("12Gi")"#,
            Some((
                "12GB",
                "CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST: '12GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT",
            |s| format!("{:?}", s.build_caps.memory_limit),
            "None",
            "16Gi",
            r#"Some("16Gi")"#,
            Some((
                "16GB",
                "CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT: '16GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S",
            |s| format!("{:?}", s.build_caps.timeout_s),
            "None",
            "3600",
            "Some(3600)",
            Some((
                "0",
                "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S: '0' is not above zero",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S",
            |s| format!("{:?}", s.build_caps.timeout_s),
            "None",
            "600",
            "Some(600)",
            Some((
                "-1",
                "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S: '-1' is not a whole number",
            )),
        ),
        // A cap below its default.
        p(
            "CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT",
            |s| format!("{:?}", s.build_caps.memory_limit),
            "None",
            "6Gi",
            r#"Some("6Gi")"#,
            Some((
                "4Gi",
                "CLOACINA_TENANT_COMPILER_MAX_*: the default memory_limit '6Gi' is above its cap '4Gi'. A cap must be at least the default (CLOACINA_TENANT_COMPILER_CPU_REQUEST, _MEMORY_REQUEST, _CPU_LIMIT, _MEMORY_LIMIT, _BUILD_TIMEOUT_S), and a request at most its limit",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CACHE_SIZE",
            |s| s.cache_size.clone(),
            "8Gi",
            "16Gi",
            "16Gi",
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_HARDENED",
            |s| s.hardened.to_string(),
            "true",
            "OFF",
            "false",
            Some((
                "Maybe",
                "CLOACINA_TENANT_COMPILER_HARDENED: 'maybe' is not true or false",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_EGRESS",
            |s| format!("{:?}", s.crate_egress),
            "Internet",
            "ALL",
            "All",
            Some((
                "Open",
                "CLOACINA_TENANT_COMPILER_EGRESS: 'open' is not internet, all or none",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_EGRESS_CIDRS",
            |s| format!("{:?}", s.egress_cidrs),
            "[]",
            "10.9.0.0/24, ,203.0.113.7/32",
            r#"["10.9.0.0/24", "203.0.113.7/32"]"#,
            Some((
                "10.0.0.0",
                "CLOACINA_TENANT_COMPILER_EGRESS_CIDRS: '10.0.0.0' is not a CIDR block",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_DATABASE_CIDRS",
            |s| format!("{:?}", s.database_cidrs),
            "[]",
            "10.1.0.0/16",
            r#"["10.1.0.0/16"]"#,
            Some((
                "10.0.0.0/40",
                "CLOACINA_TENANT_COMPILER_DATABASE_CIDRS: '10.0.0.0/40' is not a CIDR block",
            )),
        ),
        p(
            "CLOACINA_AGENT_NETWORK",
            |s| format!("{:?}", s.docker_network),
            "None",
            "cloacina-net",
            r#"Some("cloacina-net")"#,
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_HOME_SIZE",
            |s| s.home_size.clone(),
            "4Gi",
            "8Gi",
            "8Gi",
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CACHE",
            |s| format!("{:?}", s.cache.kind),
            "Volume",
            "None",
            "None",
            Some((
                "on",
                "CLOACINA_TENANT_COMPILER_CACHE: 'on' is not none, volume or sccache",
            )),
        ),
        // sccache with no bucket.
        p(
            "CLOACINA_TENANT_COMPILER_CACHE",
            |s| format!("{:?}", s.cache.kind),
            "Volume",
            "volume",
            "Volume",
            Some((
                "SCCACHE",
                "CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET: not set. CLOACINA_TENANT_COMPILER_CACHE=sccache needs it",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE",
            |s| format!("{:?}", s.cache.access_mode),
            "ReadWriteOnce",
            "ReadWriteMany",
            "ReadWriteMany",
            Some((
                "readwritemany",
                "CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE: 'readwritemany' is not ReadWriteOnce or ReadWriteMany",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE",
            |s| s.cache.size.clone(),
            "20Gi",
            "1.5Ti",
            "1.5Ti",
            Some((
                "20GB",
                "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE: '20GB' is not a storage size above zero, for example 20Gi",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
            |s| format!("{:?}", s.cache.storage_class),
            "None",
            "fast-ssd",
            r#"Some("fast-ssd")"#,
            Some((
                "Fast_SSD",
                "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS: 'Fast_SSD' is not a storage class name (lower-case letters, digits, '-' and '.')",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS",
            |s| format!("{:?}", s.python.platforms),
            "[]",
            "aarch64-linux, x86_64-linux,,aarch64-linux",
            r#"["aarch64-linux", "x86_64-linux"]"#,
            Some((
                "riscv64-linux",
                "CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS: 'riscv64-linux' is not one of aarch64-linux, x86_64-linux, aarch64-macos, x86_64-macos, x86_64-windows",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_VERSION",
            |s| format!("{:?}", s.python.version),
            "None",
            "3.12",
            r#"Some("3.12")"#,
            Some((
                "3.x",
                "CLOACINA_TENANT_COMPILER_PYTHON_VERSION: '3.x' is not major.minor, for example 3.11",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL",
            |s| format!("{:?}", s.python.index_url),
            "None",
            "https://pypi.example/simple",
            r#"Some("https://pypi.example/simple")"#,
            None,
        ),
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR",
            |s| format!("{:?}", s.python.wheel_dir),
            "None",
            "/wheels",
            r#"Some("/wheels")"#,
            Some((
                "wheels",
                "CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR: 'wheels' is not an absolute path",
            )),
        ),
        Pin {
            context: &[("CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR", "/wheels")],
            ..p(
                "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE",
                |s| s.python.offline.to_string(),
                "false",
                "Yes",
                "true",
                Some((
                    "maybe",
                    "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE: 'maybe' is not true or false",
                )),
            )
        },
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR",
            |s| format!("{:?}", s.python.uv_cache_dir),
            "None",
            "/cache/uv",
            r#"Some("/cache/uv")"#,
            Some((
                "cache",
                "CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR: 'cache' is not an absolute path",
            )),
        ),
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE",
            |s| s.python.cache_size.clone(),
            "4Gi",
            "2Gi",
            "2Gi",
            None,
        ),
        // Hardened and offline with no wheel folder.
        p(
            "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE",
            |s| s.python.offline.to_string(),
            "false",
            "0",
            "false",
            Some((
                "true",
                "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE: a hardened tenant compiler starts with an empty uv cache, so offline it needs CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR (a folder of wheels in the image)",
            )),
        ),
    ]
}

/// Reads the settings with builds on and the given pairs. The first pair
/// of a key wins.
fn read_pairs(
    pairs: Vec<(&'static str, &'static str)>,
) -> Result<Option<CompilerSettings>, String> {
    CompilerSettings::from_lookup(URL, move |k| {
        std::iter::once(("CLOACINA_TENANT_COMPILERS", "true"))
            .chain(pairs.iter().copied())
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string())
    })
}

/// Each setting has its default with no value or a value of spaces. It
/// has its value when the value is valid, and its full error when not.
#[test]
fn each_setting_has_its_default_its_value_and_its_error() {
    let mut wrong = Vec::new();
    for pin in pins() {
        let s = read_pairs(vec![]).unwrap().unwrap();
        assert_eq!((pin.field)(&s), pin.default, "{} default", pin.key);
        let s = read_pairs(vec![(pin.key, "   ")]).unwrap().unwrap();
        assert_eq!((pin.field)(&s), pin.default, "{} empty", pin.key);
        let mut pairs = vec![(pin.key, pin.valid)];
        pairs.extend_from_slice(pin.context);
        let s = read_pairs(pairs)
            .unwrap_or_else(|e| panic!("{}: {e}", pin.key))
            .unwrap();
        assert_eq!((pin.field)(&s), pin.read, "{}={}", pin.key, pin.valid);
        if let Some((value, error)) = pin.invalid {
            let err = read_pairs(vec![(pin.key, value)]).unwrap_err();
            if err != error {
                wrong.push(format!("{} {value:?} => {err:?}", pin.key));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// With two invalid values, the error is the error of the setting that the
/// function reads first.
#[test]
fn the_first_invalid_setting_gives_the_error() {
    let invalid: Vec<_> = pins()
        .into_iter()
        .filter_map(|pin| pin.invalid.map(|(value, error)| (pin.key, value, error)))
        .collect();
    for (i, (first_key, first_value, first_error)) in invalid.iter().enumerate() {
        for (later_key, later_value, _) in &invalid[i + 1..] {
            if first_key == later_key {
                continue;
            }
            let err =
                read_pairs(vec![(first_key, first_value), (later_key, later_value)]).unwrap_err();
            assert_eq!(&err, first_error, "{first_key} before {later_key}");
        }
    }
}

/// `CLOACINA_TENANT_COMPILERS` switches the builds on. The function trims
/// its value and reads it with no case. The error shows the value in lower
/// case.
#[test]
fn the_switch_of_the_builds_is_a_flag() {
    for on in ["true", " TRUE ", "1", "yes", "On"] {
        let s = CompilerSettings::from_lookup(URL, move |k| {
            (k == "CLOACINA_TENANT_COMPILERS").then(|| on.to_string())
        });
        assert!(s.unwrap().is_some(), "{on}");
    }
    for off in ["false", "0", "No", "off", "  "] {
        let s = CompilerSettings::from_lookup(URL, move |k| {
            (k == "CLOACINA_TENANT_COMPILERS").then(|| off.to_string())
        });
        assert!(s.unwrap().is_none(), "{off}");
    }
    // Builds off: no other setting is read, so an invalid one is no error.
    let s = CompilerSettings::from_lookup(URL, |k| {
        (k == "CLOACINA_TENANT_COMPILER_MAX_BUILDS").then(|| "many".to_string())
    });
    assert!(s.unwrap().is_none());
    let err = CompilerSettings::from_lookup(URL, |k| {
        (k == "CLOACINA_TENANT_COMPILERS").then(|| "MAYBE".to_string())
    })
    .unwrap_err();
    assert_eq!(
        err,
        "CLOACINA_TENANT_COMPILERS: 'maybe' is not true or false"
    );
}

// -- the build cache sccache (CLOACINA-T-1411) ---------------------------

const SCCACHE_KEYS: &[(&str, &str)] = &[
    ("CLOACINA_TENANT_COMPILERS", "true"),
    ("CLOACINA_TENANT_COMPILER_CACHE", "sccache"),
    ("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
    (
        "CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT",
        "https://s3.example.com",
    ),
    (
        "CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
        "AKIDEXAMPLE",
    ),
    (
        "CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY",
        "sccache-secret",
    ),
];

fn sccache_settings_of(pairs: &'static [(&'static str, &'static str)]) -> CompilerSettings {
    CompilerSettings::from_lookup(URL, lookup(pairs))
        .unwrap()
        .unwrap()
}

/// The settings of the bucket, with the defaults: the region `auto` with an
/// endpoint, and the key prefix `cloacina`. The debug output does not show the
/// keys.
#[test]
fn sccache_settings_are_read_with_their_defaults() {
    let s = sccache_settings_of(SCCACHE_KEYS);
    assert_eq!(s.cache.kind, CacheKind::Sccache);
    assert!(!s.uses_cache_claim());
    let sc = s.cache.sccache.clone().unwrap();
    assert_eq!(sc.bucket, "build-cache");
    assert_eq!(sc.endpoint.as_deref(), Some("https://s3.example.com"));
    assert_eq!(sc.region, "auto");
    assert_eq!(sc.key_prefix, "cloacina");
    assert_eq!(sc.access_key_id, "AKIDEXAMPLE");
    assert_eq!(sc.secret_access_key, "sccache-secret");
    let printed = format!("{s:?}");
    assert!(
        !printed.contains("sccache-secret") && !printed.contains("AKIDEXAMPLE"),
        "{printed}"
    );

    let s = sccache_settings_of(&[
        ("CLOACINA_TENANT_COMPILERS", "true"),
        ("CLOACINA_TENANT_COMPILER_CACHE", "sccache"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_REGION", "eu-west-1"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "ci/builds"),
        (
            "CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
            "AKIDEXAMPLE",
        ),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY", "s"),
    ]);
    let sc = s.cache.sccache.unwrap();
    assert_eq!(sc.endpoint, None);
    assert_eq!(sc.region, "eu-west-1");
    assert_eq!(sc.key_prefix, "ci/builds");

    // The sccache settings are read only with the cache sccache.
    let s = sccache_settings_of(&[
        ("CLOACINA_TENANT_COMPILERS", "true"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
    ]);
    assert_eq!(s.cache.kind, CacheKind::Volume);
    assert!(s.cache.sccache.is_none());
}

/// A missing or unusable sccache setting stops the server, and the error names
/// the setting.
#[test]
fn sccache_settings_that_cannot_be_used_are_refused() {
    let without = |missing: &str| {
        CompilerSettings::from_lookup(URL, |k| {
            (k != missing)
                .then(|| SCCACHE_KEYS.iter().find(|(n, _)| *n == k))
                .flatten()
                .map(|(_, v)| v.to_string())
        })
        .unwrap_err()
    };
    for missing in [
        "CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET",
        "CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
        "CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY",
    ] {
        let err = without(missing);
        assert!(err.starts_with(missing), "{err}");
        assert!(err.contains("not set"), "{err}");
    }
    // No endpoint and no region.
    let err = without("CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT");
    assert!(
        err.starts_with("CLOACINA_TENANT_COMPILER_SCCACHE_REGION"),
        "{err}"
    );
    let with_value = |key: &'static str, value: &'static str| {
        CompilerSettings::from_lookup(URL, move |k| {
            if k == key {
                Some(value.to_string())
            } else {
                SCCACHE_KEYS
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        })
        .unwrap_err()
    };
    for (key, value) in [
        (
            "CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT",
            "s3.example.com",
        ),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "/cloacina"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "cloacina/"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "a b"),
    ] {
        let err = with_value(key, value);
        assert!(err.starts_with(key), "{key}={value}: {err}");
    }
}

/// sccache needs single trust; the other caches do not.
#[test]
fn sccache_is_refused_without_single_trust() {
    let s = sccache_settings_of(SCCACHE_KEYS);
    let err = s.check_trust(false).unwrap_err();
    assert!(err.starts_with("CLOACINA_TENANT_COMPILER_CACHE"), "{err}");
    assert!(err.contains("single trust"), "{err}");
    assert!(err.contains("another tenant"), "{err}");
    s.check_trust(true).unwrap();
    for kind in [CacheKind::None, CacheKind::Volume] {
        let mut s = settings();
        s.cache.kind = kind;
        s.check_trust(false).unwrap();
    }
}

/// The Job of a build with sccache. The env has the wrapper, the bucket and
/// the key prefix of the tenant. The keys come only from the copy of the
/// Secret in the tenant namespace. The cargo home and the target directory are
/// on emptyDirs.
#[test]
fn an_sccache_job_gets_the_wrapper_the_bucket_and_the_keys_from_the_secret() {
    let s = sccache_settings_of(SCCACHE_KEYS);
    let m = job(&s);
    assert_eq!(env_value(&m, "RUSTC_WRAPPER"), "sccache");
    assert_eq!(env_value(&m, "SCCACHE_BUCKET"), "build-cache");
    assert_eq!(env_value(&m, "SCCACHE_ENDPOINT"), "https://s3.example.com");
    assert_eq!(env_value(&m, "SCCACHE_REGION"), "auto");
    assert_eq!(env_value(&m, "SCCACHE_S3_KEY_PREFIX"), "cloacina/acme");
    assert_eq!(env_value(&m, "CLOACINA_COMPILER_SCCACHE"), "true");
    for (name, key) in [
        ("AWS_ACCESS_KEY_ID", SCCACHE_SECRET_ACCESS_KEY_ID),
        ("AWS_SECRET_ACCESS_KEY", SCCACHE_SECRET_SECRET_ACCESS_KEY),
    ] {
        let e = env_of(&m).into_iter().find(|e| e["name"] == name).unwrap();
        assert_eq!(
            e["valueFrom"]["secretKeyRef"],
            serde_json::json!({ "name": SCCACHE_SECRET_NAME, "key": key })
        );
    }
    let text = m.to_string();
    assert!(
        !text.contains("sccache-secret") && !text.contains("AKIDEXAMPLE"),
        "a key is in the pod spec"
    );
    assert_eq!(
        mounts_of(&m),
        [
            ("home", "/var/cloacina/home"),
            ("cargo-home", "/var/cloacina/cargo"),
            ("target", "/workspace/target"),
            ("tmp", "/tmp"),
            ("uv-cache", "/var/cloacina/uv-cache"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    let typed: k8s_openapi::api::batch::v1::Job = serde_json::from_value(m.clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), m);

    // The other caches: none of it.
    for kind in [CacheKind::None, CacheKind::Volume] {
        let mut s = settings();
        s.cache.kind = kind;
        let names: Vec<_> = env_of(&job(&s))
            .into_iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect();
        for name in [
            "RUSTC_WRAPPER",
            "SCCACHE_BUCKET",
            "CLOACINA_COMPILER_SCCACHE",
            "AWS_ACCESS_KEY_ID",
        ] {
            assert!(!names.iter().any(|n| n == name), "{kind:?}: {name}");
        }
    }
}

/// A start copies the keys into the tenant namespace. A removal writes empty
/// values over them.
#[tokio::test]
async fn sccache_keys_are_copied_to_the_tenant_and_blanked_at_removal() {
    let ops = Arc::new(FakeKube::default());
    let b = builds(ops.clone(), sccache_settings_of(SCCACHE_KEYS));
    b.start(&start("acme", package(), true)).await.unwrap();
    let applied = ops.applied.lock().unwrap().clone();
    let secret = applied
        .iter()
        .find(|a| a.0 == KubeKind::Secret && a.2 == SCCACHE_SECRET_NAME)
        .expect("the sccache Secret");
    assert_eq!(secret.1, "cloacina-tenant-acme");
    assert_eq!(
        secret.3["stringData"],
        serde_json::json!({
            SCCACHE_SECRET_ACCESS_KEY_ID: "AKIDEXAMPLE",
            SCCACHE_SECRET_SECRET_ACCESS_KEY: "sccache-secret",
        })
    );
    assert_eq!(*ops.claims_made.lock().unwrap(), 0, "no cache claim");

    b.remove("acme").await.unwrap();
    assert!(
        ops.patches
            .lock()
            .unwrap()
            .contains(&empty_sccache_secret_patch())
    );

    // Another cache: no sccache Secret.
    let ops = Arc::new(FakeKube::default());
    builds(ops.clone(), settings())
        .start(&start("acme", package(), true))
        .await
        .unwrap();
    assert!(
        !ops.applied
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.2 == SCCACHE_SECRET_NAME)
    );
}

#[test]
fn the_database_port_is_read_from_the_url() {
    assert_eq!(database_port("postgres://u:p@db:6432/c"), 6432);
    assert_eq!(database_port("postgres://u:p@db/c"), 5432);
    assert_eq!(
        database_port("postgresql://u:p%40x@db.example:5433/c?sslmode=require"),
        5433
    );
    assert_eq!(database_port("postgres://u:p@[2001:db8::1]:7000/c"), 7000);
    assert_eq!(database_port("postgres://db"), 5432);
}

// -- the Docker side (CLOACINA-T-1410) -----------------------------------

#[derive(Default)]
struct FakeDocker {
    containers: Mutex<Vec<BuildContainer>>,
    ends: Mutex<HashMap<String, ContainerEnd>>,
    started: Mutex<Vec<CompilerContainer>>,
    removed: Mutex<Vec<String>>,
    /// The origins of the containers with no deployment label.
    origins: Mutex<HashMap<String, ContainerOrigin>>,
}

impl FakeDocker {
    /// Adds a container of an earlier version, with no deployment label.
    fn add_unlabelled(&self, id: &str, build_id: Option<&str>, url: &str, network: &str) {
        self.add(id, "acme", build_id, true);
        self.containers.lock().unwrap().last_mut().unwrap().labelled = false;
        self.origins.lock().unwrap().insert(
            id.to_string(),
            ContainerOrigin {
                database_url: url.to_string(),
                network: Some(network.to_string()),
            },
        );
    }

    fn add(&self, id: &str, tenant: &str, build_id: Option<&str>, running: bool) {
        self.containers.lock().unwrap().push(BuildContainer {
            id: id.to_string(),
            tenant_id: tenant.to_string(),
            build_id: build_id.map(str::to_string),
            running,
            labelled: true,
        });
    }
}

#[async_trait]
impl CompilerContainerOps for FakeDocker {
    async fn list_containers(&self) -> Result<Vec<BuildContainer>, ActuatorError> {
        Ok(self.containers.lock().unwrap().clone())
    }
    async fn container_end(&self, id: &str) -> Result<ContainerEnd, ActuatorError> {
        Ok(self.ends.lock().unwrap()[id])
    }
    async fn container_origin(&self, id: &str) -> Result<Option<ContainerOrigin>, ActuatorError> {
        Ok(self.origins.lock().unwrap().get(id).cloned())
    }
    async fn start_container(&self, spec: CompilerContainer) -> Result<(), ActuatorError> {
        let id = format!("c{}", self.started.lock().unwrap().len());
        self.add(&id, &spec.tenant_id, Some(&spec.build_id.clone()), true);
        self.started.lock().unwrap().push(spec);
        Ok(())
    }
    async fn remove_container(&self, id: &str) -> Result<(), ActuatorError> {
        self.removed.lock().unwrap().push(id.to_string());
        self.containers.lock().unwrap().retain(|c| c.id != id);
        Ok(())
    }
}

fn docker(
    ops: Arc<FakeDocker>,
    settings: CompilerSettings,
) -> (DockerBuilds, Arc<FakeCredentials>) {
    let credentials = Arc::new(FakeCredentials::default());
    (
        DockerBuilds::new(ops, settings, credentials.clone(), "d1".to_string()),
        credentials,
    )
}

/// One container for each build, with the labels, `--build-id`, the build
/// role URL and the cache volume of the tenant. A second build of the tenant
/// while the first runs gets the same URL.
#[tokio::test]
async fn docker_runs_one_container_per_build() {
    let ops = Arc::new(FakeDocker::default());
    let mut s = python_settings();
    s.cache.kind = CacheKind::Volume;
    s.docker_network = Some("cloacina-net".to_string());
    let (d, credentials) = docker(ops.clone(), s);

    d.start(&start("acme", package(), true)).await.unwrap();
    d.start(&start(
        "acme",
        BuildRun::Maintenance { limits: vec![] },
        false,
    ))
    .await
    .unwrap();
    let started = ops.started.lock().unwrap().clone();
    assert_eq!(started.len(), 2);
    assert_eq!(credentials.issued.lock().unwrap().len(), 1);
    let c = &started[0];
    assert_eq!(c.tenant_id, "acme");
    assert_eq!(c.build_id, ID);
    assert_eq!(started[1].build_id, MAINTENANCE);
    assert_eq!(c.args[..2], ["--build-id".to_string(), ID.to_string()]);
    assert_eq!(started[1].args[0], "--maintenance");
    assert_eq!(pair(&c.args, "--tenant-schema"), "acme");
    assert_eq!(
        pair(&c.args, "--cargo-target-dir"),
        "/var/cloacina/cache/target/acme_etl"
    );
    assert!(
        !c.args.iter().any(|a| a == "--home"),
        "the image's own filesystem"
    );
    assert_eq!(c.network.as_deref(), Some("cloacina-net"));
    // CLOACINA-T-1498: each build container has its own pids limit.
    assert_eq!(c.pids_limit, DOCKER_BUILD_PIDS_LIMIT);
    assert_eq!(started[1].pids_limit, DOCKER_BUILD_PIDS_LIMIT);
    assert_eq!(
        c.volume,
        Some((
            "cloacina-compiler-cache-d1-acme".to_string(),
            "/var/cloacina/cache".to_string()
        ))
    );
    let url = c
        .env
        .iter()
        .find(|e| e.starts_with("DATABASE_URL="))
        .unwrap();
    assert!(url.contains("buildpw1") && !url.contains("s3cret"), "{url}");
    assert_eq!(
        started[1]
            .env
            .iter()
            .find(|e| e.starts_with("DATABASE_URL=")),
        Some(url)
    );
    assert!(
        c.env
            .contains(&"CARGO_HOME=/var/cloacina/cache/cargo".to_string())
    );
    assert!(
        c.env
            .iter()
            .any(|e| e.starts_with("CLOACINA_COMPILER_PYTHON_INDEX_URL="))
    );

    // Cache `none`: no volume, the image's own target folder.
    let ops = Arc::new(FakeDocker::default());
    let mut s = settings();
    s.cache.kind = CacheKind::None;
    let (d, _) = docker(ops.clone(), s);
    d.start(&start("acme", package(), true)).await.unwrap();
    let c = ops.started.lock().unwrap()[0].clone();
    assert_eq!(c.volume, None);
    assert_eq!(pair(&c.args, "--cargo-target-dir"), "/workspace/target");
    assert!(!c.env.iter().any(|e| e.starts_with("CARGO_HOME=")));

    // A new password when the tenant has no live build.
    let (d, credentials) = docker(Arc::new(FakeDocker::default()), settings());
    d.start(&start("acme", package(), true)).await.unwrap();
    d.start(&start("acme", package(), true)).await.unwrap();
    assert_eq!(credentials.issued.lock().unwrap().len(), 2);
    // A server that started again has no URL: it issues one.
    let (d, credentials) = docker(Arc::new(FakeDocker::default()), settings());
    d.start(&start("acme", package(), false)).await.unwrap();
    assert_eq!(credentials.issued.lock().unwrap().len(), 1);
}

/// CLOACINA-T-1411: a Docker build with sccache gets the wrapper, the bucket,
/// the key prefix of the tenant and the keys in its environment. It gets no
/// cache volume.
#[tokio::test]
async fn docker_builds_with_sccache_get_the_bucket_and_the_keys() {
    let ops = Arc::new(FakeDocker::default());
    let (d, _) = docker(ops.clone(), sccache_settings_of(SCCACHE_KEYS));
    d.start(&start("acme", package(), true)).await.unwrap();
    let c = ops.started.lock().unwrap()[0].clone();
    assert_eq!(c.volume, None);
    assert_eq!(pair(&c.args, "--cargo-target-dir"), "/workspace/target");
    for e in [
        "RUSTC_WRAPPER=sccache",
        "SCCACHE_BUCKET=build-cache",
        "SCCACHE_ENDPOINT=https://s3.example.com",
        "SCCACHE_REGION=auto",
        "SCCACHE_S3_KEY_PREFIX=cloacina/acme",
        "CLOACINA_COMPILER_SCCACHE=true",
        "AWS_ACCESS_KEY_ID=AKIDEXAMPLE",
        "AWS_SECRET_ACCESS_KEY=sccache-secret",
    ] {
        assert!(c.env.contains(&e.to_string()), "{e}: {:?}", c.env);
    }

    let ops = Arc::new(FakeDocker::default());
    let (d, _) = docker(ops.clone(), settings());
    d.start(&start("acme", package(), true)).await.unwrap();
    let c = ops.started.lock().unwrap()[0].clone();
    assert!(
        !c.env
            .iter()
            .any(|e| e.starts_with("RUSTC_WRAPPER=") || e.starts_with("AWS_"))
    );
}

/// The build side reads an exited container as it reads an ended Job:
/// OOMKilled, a non-zero exit, exit 0. A running container is live. The old
/// compiler (no build id) is not a build.
#[tokio::test]
async fn docker_reads_how_each_container_ended() {
    let ops = Arc::new(FakeDocker::default());
    let ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
    ops.add("run", "acme", Some(&ids[0].to_string()), true);
    ops.add("oom", "acme", Some(&ids[1].to_string()), false);
    ops.add("bad", "acme", Some(&ids[2].to_string()), false);
    ops.add("ok", "acme", Some(&ids[3].to_string()), false);
    ops.add("maint", "acme", Some(MAINTENANCE), true);
    ops.add("old", "acme", None, true);
    {
        let mut ends = ops.ends.lock().unwrap();
        ends.insert(
            "oom".into(),
            ContainerEnd {
                exit_code: 137,
                oom_killed: true,
            },
        );
        ends.insert(
            "bad".into(),
            ContainerEnd {
                exit_code: 1,
                oom_killed: false,
            },
        );
        ends.insert(
            "ok".into(),
            ContainerEnd {
                exit_code: 0,
                oom_killed: false,
            },
        );
    }
    let (d, _) = docker(ops.clone(), settings());
    let list = d.list().await.unwrap();
    assert_eq!(list.len(), 5);
    assert!(list[0].is_running());
    assert_eq!(list[0].package_id, Some(ids[0]));
    assert_eq!(
        list[1].state,
        BuildState::Failed {
            kind: FailureKind::Oom,
            detail: "OOMKilled (exit 137)".to_string()
        }
    );
    assert_eq!(
        list[2].state,
        BuildState::Failed {
            kind: FailureKind::Exit,
            detail: "exit 1".to_string()
        }
    );
    assert_eq!(list[3].state, BuildState::Succeeded);
    assert_eq!(list[4].package_id, None);

    d.delete(&list[1]).await.unwrap();
    assert_eq!(*ops.removed.lock().unwrap(), ["oom"]);
}

/// At the upgrade, the compiler containers without a build id go, and the
/// build containers stay. A tenant removal removes all containers of that
/// tenant.
#[tokio::test]
async fn docker_removes_the_old_compilers_and_a_removed_tenants_builds() {
    let ops = Arc::new(FakeDocker::default());
    ops.add("old-acme", "acme", None, true);
    ops.add("old-beta", "beta", None, true);
    ops.add("build-acme", "acme", Some(ID), true);
    ops.add("build-beta", "beta", Some(ID), true);
    let (d, _) = docker(ops.clone(), settings());

    d.remove_old("acme").await.unwrap();
    assert_eq!(*ops.removed.lock().unwrap(), ["old-acme"]);

    d.remove("beta").await.unwrap();
    let left: Vec<String> = ops
        .containers
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.id.clone())
        .collect();
    assert_eq!(left, ["build-acme"]);
    d.remove("beta").await.unwrap();
}

/// CLOACINA-T-1761: a compiler container of an earlier version has no
/// deployment label. The build side owns it when it builds for the same database
/// on the same network. It leaves each other one alone.
#[tokio::test]
async fn docker_containers_with_no_deployment_label_are_owned_by_their_database() {
    let ops = Arc::new(FakeDocker::default());
    let mut s = settings();
    s.database_url = "postgres://admin:s3cret@db/cloacina".to_string();
    s.docker_network = Some("one_default".to_string());
    let ours = "postgres://build:old@db:5432/cloacina?sslmode=disable";
    ops.add_unlabelled("ours", Some(ID), ours, "one_default");
    ops.add_unlabelled("ours-old", None, ours, "one_default");
    ops.add_unlabelled("other-network", Some(MAINTENANCE), ours, "two_default");
    ops.add_unlabelled(
        "other-database",
        None,
        "postgres://build:old@db:5432/staging",
        "one_default",
    );
    ops.add_unlabelled("not-a-url", Some(ID), "db", "one_default");
    let (d, _) = docker(ops.clone(), s);

    let listed: Vec<String> = d
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.name)
        .collect();
    assert_eq!(listed, ["ours"]);
    d.remove_old("acme").await.unwrap();
    assert_eq!(*ops.removed.lock().unwrap(), ["ours-old"]);
    d.remove("acme").await.unwrap();
    assert_eq!(*ops.removed.lock().unwrap(), ["ours-old", "ours"]);

    // With no network setting, the daemon shows `default` or `bridge`.
    assert_eq!(network_name(Some("bridge")), network_name(None));
    assert_eq!(network_name(Some("default")), network_name(None));
}

/// The agent keys of one deployment: the ids that it made.
#[derive(Default)]
struct OwnKeys {
    made: Mutex<Vec<String>>,
}

#[async_trait]
impl super::super::docker::KeyMinter for OwnKeys {
    async fn mint(&self, _: &str) -> Result<super::super::docker::MintedKey, ActuatorError> {
        let id = Uuid::new_v4().to_string();
        self.made.lock().unwrap().push(id.clone());
        Ok(super::super::docker::MintedKey {
            id,
            plaintext: "clk_test".to_string(),
        })
    }
    async fn agent_key_state(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<super::super::docker::AgentKeyState, ActuatorError> {
        use super::super::docker::AgentKeyState;
        Ok(if self.has_key(tenant_id, key_id).await? {
            AgentKeyState::Live
        } else {
            AgentKeyState::Invalid
        })
    }
    async fn has_key(&self, _: &str, key_id: &str) -> Result<bool, ActuatorError> {
        Ok(self.made.lock().unwrap().iter().any(|k| k == key_id))
    }
    async fn revoke(&self, _: &str) -> Result<(), ActuatorError> {
        Ok(())
    }
    async fn revoke_others(&self, _: &str, _: &[String]) -> Result<u32, ActuatorError> {
        Ok(0)
    }
    async fn revoke_older(&self, _: &str, _: &[String]) -> Result<u32, ActuatorError> {
        Ok(0)
    }
}

/// The Docker actuator of the server of `deployment` on `daemon`.
fn server_on(
    daemon: &super::super::fake_daemon::FakeDaemon,
    deployment: &str,
) -> super::super::docker::DockerActuator {
    use super::super::docker::{DockerActuator, DockerConfig};
    let config = DockerConfig {
        image: "cloacina-agent:latest".to_string(),
        network: None,
        server_url: "http://server:8080".to_string(),
        agent_log_format: Default::default(),
    };
    let ops = daemon.ops(deployment);
    DockerActuator::new(ops.clone(), Arc::new(OwnKeys::default()), config).with_compilers(
        ops,
        settings(),
        Arc::new(FakeCredentials::default()),
        deployment,
    )
}

/// CLOACINA-T-1761: two servers with two databases use one Docker daemon, each
/// with the tenant `public`. Each one lists, counts and removes only its own
/// agents and builds.
#[tokio::test]
async fn two_servers_on_one_daemon_leave_each_others_containers_alone() {
    use super::super::FleetActuator;
    use super::super::deployment::LABEL_DEPLOYMENT;

    let daemon = super::super::fake_daemon::FakeDaemon::start().await;
    let (one, two) = (server_on(&daemon, "d1"), server_on(&daemon, "d2"));

    // Agents: the second server starts its own, and takes none of the first.
    assert_eq!(one.reconcile("public", 2).await.unwrap().spawned, 2);
    let out = two.reconcile("public", 1).await.unwrap();
    assert_eq!((out.spawned, out.stopped, out.running), (1, 0, 1));
    let out = one.reconcile("public", 2).await.unwrap();
    assert_eq!((out.spawned, out.stopped, out.running), (0, 0, 2));

    // Builds: one of each server. An ended build is there for its server only.
    let build = start("public", package(), true);
    one.start_build(&build).await.unwrap();
    two.start_build(&build).await.unwrap();
    let first = one.list_builds().await.unwrap();
    assert_eq!(first.len(), 1);
    daemon.end(&first[0].name);
    assert_eq!(
        one.list_builds().await.unwrap()[0].state,
        BuildState::Succeeded
    );
    let second = two.list_builds().await.unwrap();
    assert_eq!(second.len(), 1);
    assert!(second[0].is_running());

    // The two builds have two cache volumes.
    let volumes: Vec<String> = [&first[0].name, &second[0].name]
        .iter()
        .map(|id| daemon.containers.lock().unwrap()[*id].body["HostConfig"]["Binds"][0].to_string())
        .collect();
    assert!(volumes[0].contains("cache-d1-public:"), "{volumes:?}");
    assert!(volumes[1].contains("cache-d2-public:"), "{volumes:?}");

    // The second server deletes the tenant: only its containers go.
    two.remove_old_compilers("public").await.unwrap();
    two.remove_compiler("public").await.unwrap();
    two.remove_agents("public").await.unwrap();
    assert!(daemon.with_label(LABEL_DEPLOYMENT, "d2").is_empty());
    assert_eq!(daemon.with_label(LABEL_DEPLOYMENT, "d1").len(), 3);

    // The first server after a restart, and a replica of it, own the same ones.
    assert_eq!(
        server_on(&daemon, "d1").list_builds().await.unwrap().len(),
        1
    );
}
