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

//! The Glue catalog and the table reads of the members.
//!
//! The catalog is the `iceberg` crate's Glue catalog. Its Glue client and
//! the S3 storage of its metadata files ([`crate::storage`]) get region,
//! endpoint and credentials from the AWS SDK's default chain
//! (COLLIERY-I-0697, A2): this crate reads no credential variable and puts
//! no key in the catalog's properties.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use aws_config::SdkConfig;
use cloacina_constructor_contract::ConstructorError;
use iceberg::spec::Snapshot;
use iceberg::table::Table;
use iceberg::{Catalog, CatalogBuilder, ErrorKind, NamespaceIdent, TableIdent};
use iceberg_catalog_glue::{
    GLUE_CATALOG_PROP_CATALOG_ID, GLUE_CATALOG_PROP_URI, GLUE_CATALOG_PROP_WAREHOUSE, GlueCatalog,
    GlueCatalogBuilder,
};

use crate::spec::{SnapshotInfo, err};
use crate::storage::SdkS3StorageFactory;

/// Where a table is: the catalog settings of a member.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct CatalogConfig {
    /// Empty: the default chain gives it.
    pub region: String,
    /// Empty: AWS, or `AWS_ENDPOINT_URL` through the default chain.
    pub endpoint: String,
    /// Empty: the catalog of the account.
    pub catalog_id: String,
    /// The warehouse, for example `s3://bucket/warehouse`. The catalog puts
    /// new tables under it; reads do not use it.
    pub warehouse: String,
}

/// The SDK configuration of a region and endpoint, from the default chain.
pub async fn sdk_config(region: &str, endpoint: &str) -> SdkConfig {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !region.is_empty() {
        loader = loader.region(aws_config::Region::new(region.to_string()));
    }
    if !endpoint.is_empty() {
        loader = loader.endpoint_url(endpoint);
    }
    loader.load().await
}

/// The endpoint of a config, or the one the default chain gives
/// (`AWS_ENDPOINT_URL`). Empty: AWS.
pub fn endpoint(cfg: &CatalogConfig, sdk: &SdkConfig) -> String {
    if cfg.endpoint.is_empty() {
        sdk.endpoint_url().unwrap_or_default().to_string()
    } else {
        cfg.endpoint.clone()
    }
}

/// The S3 client of the storage, made as `cloacina-provider-s3` makes it:
/// path style (`https://host/bucket/key`) with an endpoint, as
/// S3-compatible stores and the AWS Emulator need.
pub fn s3_client(sdk: &SdkConfig, endpoint: &str) -> aws_sdk_s3::Client {
    let mut conf = aws_sdk_s3::config::Builder::from(sdk);
    if !endpoint.is_empty() {
        conf = conf.force_path_style(true);
    }
    aws_sdk_s3::Client::from_conf(conf.build())
}

/// The catalog properties of a config. `sdk` gives the region and the
/// endpoint when the config leaves them empty. No credential goes in them:
/// the Glue client of the catalog takes the default chain.
pub fn catalog_props(cfg: &CatalogConfig, sdk: &SdkConfig) -> HashMap<String, String> {
    let mut props = HashMap::new();
    props.insert(
        GLUE_CATALOG_PROP_WAREHOUSE.to_string(),
        if cfg.warehouse.is_empty() {
            // The crate needs one; reads do not use it.
            "s3://unused".to_string()
        } else {
            cfg.warehouse.clone()
        },
    );
    if !cfg.catalog_id.is_empty() {
        props.insert(
            GLUE_CATALOG_PROP_CATALOG_ID.to_string(),
            cfg.catalog_id.clone(),
        );
    }
    let endpoint = endpoint(cfg, sdk);
    if !endpoint.is_empty() {
        props.insert(GLUE_CATALOG_PROP_URI.to_string(), endpoint);
    }
    if let Some(region) = sdk.region() {
        props.insert("region_name".to_string(), region.to_string());
    }
    props
}

/// A new catalog.
pub async fn new_catalog(cfg: &CatalogConfig) -> Result<GlueCatalog, ConstructorError> {
    let sdk = sdk_config(&cfg.region, &cfg.endpoint).await;
    let storage = SdkS3StorageFactory::new(s3_client(&sdk, &endpoint(cfg, &sdk)));
    GlueCatalogBuilder::default()
        .with_storage_factory(Arc::new(storage))
        .load("glue", catalog_props(cfg, &sdk))
        .await
        .map_err(|e| err(format!("iceberg glue catalog: {e}")))
}

/// The catalog of a config, made once for each tokio runtime of the provider
/// load.
///
/// The Glue client and the S3 client of a catalog keep their connections,
/// and the task that drives a connection runs on the runtime that opened
/// it. A catalog used from a second runtime can get a connection whose
/// runtime is gone: the call fails with `DispatchGone` (CLOACINA-T-1405).
/// So the runtime is a part of the key. A loaded provider has one runtime
/// until the host stops it; the next call then starts a new runtime and
/// gets a new catalog.
pub async fn catalog(cfg: &CatalogConfig) -> Result<Arc<GlueCatalog>, ConstructorError> {
    type Key = (tokio::runtime::Id, CatalogConfig);
    static CATALOGS: OnceLock<Mutex<HashMap<Key, Arc<GlueCatalog>>>> = OnceLock::new();
    let map = CATALOGS.get_or_init(Default::default);
    let key = (tokio::runtime::Handle::current().id(), cfg.clone());
    if let Some(c) = map.lock().unwrap().get(&key) {
        return Ok(c.clone());
    }
    let c = Arc::new(new_catalog(cfg).await?);
    Ok(map.lock().unwrap().entry(key).or_insert(c).clone())
}

/// The ident of `database`.`table`.
pub fn ident(database: &str, table: &str) -> Result<TableIdent, ConstructorError> {
    if database.trim().is_empty() || table.trim().is_empty() {
        return Err(err("the config `database` and `table` must both be set"));
    }
    Ok(TableIdent::new(
        NamespaceIdent::new(database.to_string()),
        table.to_string(),
    ))
}

/// Loads a table. A table or database that is not there fails with a
/// message that names both.
pub async fn load_table(
    catalog: &dyn Catalog,
    database: &str,
    table: &str,
) -> Result<Table, ConstructorError> {
    let id = ident(database, table)?;
    match catalog.load_table(&id).await {
        Ok(t) => Ok(t),
        Err(e) => {
            let text = e.to_string();
            let missing = matches!(
                e.kind(),
                ErrorKind::TableNotFound | ErrorKind::NamespaceNotFound
            ) || text.contains("EntityNotFound");
            if missing {
                Err(err(format!(
                    "iceberg table `{database}`.`{table}` is not in the Glue catalog: {text}"
                )))
            } else {
                Err(err(format!(
                    "iceberg load table `{database}`.`{table}`: {text}"
                )))
            }
        }
    }
}

pub fn snapshot_info(s: &Snapshot) -> SnapshotInfo {
    let timestamp = s
        .timestamp()
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default();
    SnapshotInfo {
        snapshot_id: s.snapshot_id(),
        parent_snapshot_id: s.parent_snapshot_id(),
        sequence_number: s.sequence_number(),
        timestamp_ms: s.timestamp_ms(),
        timestamp,
        operation: s.summary().operation.as_str().to_string(),
        summary: s
            .summary()
            .additional_properties
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
    }
}

/// The snapshots of a table, oldest first, and its current snapshot.
#[derive(Debug, Clone)]
pub struct TableSnapshots {
    pub snapshots: Vec<SnapshotInfo>,
    pub current: Option<SnapshotInfo>,
    pub metadata_location: String,
}

pub fn table_snapshots(t: &Table) -> TableSnapshots {
    let m = t.metadata();
    let mut snapshots: Vec<SnapshotInfo> = m.snapshots().map(|s| snapshot_info(s)).collect();
    crate::spec::sort(&mut snapshots);
    TableSnapshots {
        snapshots,
        current: m.current_snapshot().map(|s| snapshot_info(s)),
        metadata_location: t.metadata_location().unwrap_or_default().to_string(),
    }
}

/// Loads a table and reads its snapshots.
pub async fn read_snapshots(
    cfg: &CatalogConfig,
    database: &str,
    table: &str,
) -> Result<TableSnapshots, ConstructorError> {
    let c = catalog(cfg).await?;
    let t = load_table(c.as_ref(), database, table).await?;
    Ok(table_snapshots(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn props_take_the_endpoint_and_region_and_no_credentials() {
        let sdk = SdkConfig::builder()
            .region(aws_config::Region::new("eu-west-1"))
            .endpoint_url("https://192.0.2.10:9297")
            .build();
        let p = catalog_props(
            &CatalogConfig {
                warehouse: "s3://lake/wh".into(),
                ..Default::default()
            },
            &sdk,
        );
        assert_eq!(p["uri"], "https://192.0.2.10:9297");
        assert_eq!(p["region_name"], "eu-west-1");
        assert_eq!(p["warehouse"], "s3://lake/wh");
        assert!(!p.contains_key("catalog_id"));
        for k in p.keys() {
            assert!(
                !k.contains("access") && !k.contains("secret") && !k.contains("token"),
                "no credential in the props: {k}"
            );
        }
        // No endpoint: AWS, no `uri`.
        let p = catalog_props(
            &CatalogConfig {
                catalog_id: "123456789012".into(),
                ..Default::default()
            },
            &SdkConfig::builder().build(),
        );
        assert!(!p.contains_key("uri"));
        assert_eq!(p["catalog_id"], "123456789012");
    }

    /// CLOACINA-T-1405: a catalog keeps connections that live on the
    /// runtime that opened them, so each runtime gets its own catalog.
    #[test]
    fn each_runtime_gets_its_own_catalog() {
        fn on_a_new_runtime(cfg: &CatalogConfig) -> (Arc<GlueCatalog>, Arc<GlueCatalog>) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async { (catalog(cfg).await.unwrap(), catalog(cfg).await.unwrap()) })
        }
        // Makes clients only: no call goes to this endpoint.
        let cfg = CatalogConfig {
            region: "us-east-1".into(),
            endpoint: "https://192.0.2.10:9297".into(),
            warehouse: "s3://lake/t1405-runtimes".into(),
            ..Default::default()
        };
        let (a1, a2) = on_a_new_runtime(&cfg);
        assert!(Arc::ptr_eq(&a1, &a2), "one catalog for one runtime");
        let (b1, _) = on_a_new_runtime(&cfg);
        assert!(!Arc::ptr_eq(&a1, &b1), "a new runtime gets a new catalog");
    }

    #[test]
    fn an_empty_database_or_table_is_refused() {
        assert!(ident("", "t").is_err());
        assert!(ident("db", " ").is_err());
        assert_eq!(ident("db", "t").unwrap().name(), "t");
    }
}
