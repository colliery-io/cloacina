---
title: "AWS Providers"
description: "The members, config, params and credentials of the first-party AWS providers"
sidebar:
  order: 10
---

This page describes the first-party AWS providers. Each one is a **native**
provider: it runs on the agents of the tenant, and its grants are advisory.
To use a member, see [Consume a Constructor
Provider](../../how-to/constructors/consume-a-provider/). To pin the tier,
set `runtime = "native"` on the `constructor!`, `#[trigger]`,
`cloaca.constructor` or `@cloaca.trigger` that uses a member.

## Credentials

The AWS providers read no credential variable themselves. Each member gets
its credentials, and its region when `region` is empty, from the default
credential chain of the AWS SDK for Rust. The chain tries these sources, in
this order, and uses the first that it finds:

1. The variables `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and, for
   temporary keys, `AWS_SESSION_TOKEN`.
2. The shared files `~/.aws/config` and `~/.aws/credentials`, with
   `AWS_PROFILE`.
3. Workload identity: `AWS_ROLE_ARN` and `AWS_WEB_IDENTITY_TOKEN_FILE`. On
   Amazon EKS, the service account of the agent pool sets these two.
4. The container credentials of ECS or of EKS Pod Identity, or the
   instance metadata of EC2.

The build of the providers has no AWS SSO and no `credential_process`. A
profile that uses one of them gives no credentials.

On Kubernetes, give the agents of a tenant an IAM role through workload
identity (see [Give the Agents of a Tenant an AWS IAM
Role](../../how-to/service/give-the-agents-of-a-tenant-an-aws-iam-role/)).
The variables of source 1 come before workload identity. Or put the variables of source 1 in the `cloacina-tenant-env`
Secret of the tenant (see [Give the agents of a tenant their provider
credentials](../../how-to/service/deploy-an-execution-agent-fleet/#give-the-agents-of-a-tenant-their-provider-credentials)).
The client of a member keeps its credentials and gets new ones before they
expire.

`AWS_ENDPOINT_URL` sends the calls to another
endpoint, for example the AWS Emulator in tests (see [Test against the AWS
Emulator](../../contributing/aws-emulator/)).

## `cloacina-provider-s3`

Use it to read and write S3 objects. It also gives a URL for an object to a
system that has no AWS credentials, and starts a workflow when new objects
arrive.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `get_object` | task | `region`, `bucket`, `prefix`, `endpoint`, `key`, `output_dir` | `object_key` | `object_key`, `size`, `etag`, `content_type`, and `body`, `body_base64` or `file_path` |
| `put_object` | task | `region`, `bucket`, `prefix`, `endpoint`, `key`, `content_type` | `object_key`, `body` or `file_path` | `object_key`, `size`, `etag` |
| `list` | task | `region`, `bucket`, `prefix`, `endpoint`, `max_keys` | `list_prefix` | `keys`, `key_count` |
| `copy` | task | `region`, `bucket`, `prefix`, `endpoint`, `source_key`, `dest_key`, `dest_bucket` | `from_key`, `to_key` | `source_key`, `dest_key`, `dest_bucket`, `etag` |
| `delete` | task | `region`, `bucket`, `prefix`, `endpoint`, `key` | `object_keys` or `object_key` | `deleted`, `deleted_count` |
| `presign_get` | task | `region`, `bucket`, `prefix`, `endpoint`, `key`, `expires_secs` | `object_key` | `url`, `method`, `headers`, `expires_at`, `object_key` |
| `presign_put` | task | `region`, `bucket`, `prefix`, `endpoint`, `key`, `expires_secs` | `object_key` | `url`, `method`, `headers`, `expires_at`, `object_key` |
| `new_objects` | trigger | `region`, `bucket`, `prefix`, `endpoint`, `start_after`, `fire_on_existing`, `max_keys` | none | `keys`, `key_count`, `bucket` |

Give each config field but `fire_on_existing`, which defaults to `false`.
Give an empty string for a text field that you do not use.

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `region` | string | The AWS region, for example `eu-west-1`. Empty: the default chain gives the region (`AWS_REGION`, the profile, or the metadata). |
| `bucket` | string | The bucket. For `copy`, the bucket of the source. |
| `prefix` | string | Put in front of each key, as it is: the prefix `incoming/` and the key `a.csv` give the S3 key `incoming/a.csv`. The keys in the params and in the context are relative to the prefix. Empty: the keys are the S3 keys. For `list` and `new_objects`, the prefix to list. |
| `endpoint` | string | The URL of an S3-compatible store, for example `https://minio.example.internal:9000`. With an endpoint, the member uses path-style addressing. Empty: AWS, or `AWS_ENDPOINT_URL` when it is set. |
| `key` | string | The key, relative to `prefix`. Empty: the key comes from the `object_key` param. |
| `output_dir` | string | `get_object`: the directory for an object over 1 MiB. Empty: an object over 1 MiB fails the task. |
| `content_type` | string | `put_object`: the `Content-Type` of the object. Empty: none is sent. |
| `max_keys` | integer | `list`: the most keys that the task takes. One more key fails the task. `new_objects`: the most keys that one fire takes, from 1 to 1000. |
| `source_key`, `dest_key` | string | `copy`: the source and the destination keys, relative to `prefix`. Empty: the key comes from `from_key` or `to_key`. |
| `dest_bucket` | string | `copy`: the destination bucket. Empty: `bucket`. |
| `expires_secs` | integer | `presign_get`, `presign_put`: the life of the URL in seconds, from 1 to 604800 (7 days). |
| `start_after` | string | `new_objects`: with no cursor, the trigger starts after this key (relative to `prefix`). Empty: see `fire_on_existing`. |
| `fire_on_existing` | boolean | `new_objects`: with no cursor and an empty `start_after`. `false` (the default): the first poll does not fire on the keys already under `prefix`. `true`: the first poll fires on them. |
| `object_key` | string, optional | The key of one run, when `key` is empty. |
| `object_keys` | array of strings, optional | `delete`: the keys of one run, when `key` is empty. |
| `body` | string or JSON, optional | `put_object`: the body to write. A string is written as it is. Another JSON value is written as JSON text. |
| `file_path` | string, optional | `put_object`: the file to write, in place of `body`. |
| `list_prefix` | string, optional | `list`: a longer prefix for one run, under `prefix`. |
| `from_key`, `to_key` | string, optional | `copy`: the source and the destination keys of one run. |

The params come from the context. The member uses a key that you set in the
config, also when an earlier task put a different key in the context.

`get_object` puts `body` in the context, and `put_object` reads `body` from
the context. Thus a `put_object` node after a `get_object` node writes the
body that `get_object` read, unless a task changes it.

### What `get_object` puts in the context

| Key | When | Value |
|---|---|---|
| `object_key` | always | The key, relative to `prefix`. |
| `size` | always | The size of the object in bytes. |
| `etag` | always | The ETag of the object. |
| `content_type` | always | The `Content-Type` of the object, or `null`. |
| `body` | an object of 1 MiB or less that is UTF-8 text | The object as text. |
| `body_base64` | an object of 1 MiB or less that is not UTF-8 text | The object in base64. |
| `file_path` | an object over 1 MiB | The path of the file: `<output_dir>/<key>`. |

The member writes a large object to the file while it reads it, so memory
does not hold the object. It makes the directories of the key under
`output_dir`. It replaces a file that exists. Nothing deletes the file. Some
keys cannot be a file name: a key that starts with `/`, or that has an
empty, `.` or `..` part. Such a key fails the task when the object is over
1 MiB.

### `list`

`list` gives the keys in S3 key order (by bytes). A listing with more than
`max_keys` keys fails the task. Use a longer prefix, or raise `max_keys`.
`keys` has the keys relative to `prefix`.

### `copy` and `delete`

`copy` makes one copy with one S3 call. S3 does not copy an object over
5 GiB in one call: such a copy fails.

`delete` deletes each key with one S3 call. S3 gives success for the delete
of a key that does not exist. Thus `deleted` names each key that the task
got, also a key that did not exist.

### Presigned URLs

`presign_get` and `presign_put` make a URL that a client with no AWS
credentials can use with a plain HTTP `GET` or `PUT`, until `expires_at`. The
member signs the URL with its own credentials. It does not call S3.

- Send each header of `headers` with the request.
- `expires_at` is the time in UTC, in RFC 3339.
- A URL that a member signs with temporary credentials stops working when
  those credentials expire, also before `expires_at`. Workload identity and
  other IAM roles give temporary credentials. The client gets new
  credentials before the old ones expire, so a URL can have less time than
  one full role session. See [Presigned URLs and the role
  session](../../how-to/service/give-the-agents-of-a-tenant-an-aws-iam-role/#presigned-urls-and-the-role-session).
  Keep `expires_secs` short, or sign with the keys of
  an IAM user when a URL must work for days.
- Anybody who has the URL can use it until it expires. Do not write it to a
  log.

### When `new_objects` fires

Each poll lists the keys under `prefix` that sort after the cursor:

1. A poll that finds keys fires. The fire context has `keys` (relative to
   `prefix`, in key order), `key_count` and `bucket`. The trigger keeps the
   last S3 key in its cursor: `{"last_key": "<prefix><key>"}`.
2. A poll that finds no key skips. The cursor stays.
3. One fire takes at most `max_keys` keys. The next poll takes the keys
   after them.

With no cursor, the first poll starts after `start_after`. With an empty
`start_after`, `fire_on_existing` decides what the first poll does with the
keys that are under `prefix` now:

- `false` (the default): the first poll does not fire. It stores the last of these keys
  as the cursor (`""` when there is none), so only keys added after it
  fire. This is the same as `new_rows` of the postgres provider and
  `schema_changed` of the glue provider. To find the last key, the first
  poll lists the whole prefix: one S3 list call for each 1000 keys.
- `true`: the first poll fires on these keys, `max_keys` at a time.

The engine stores the cursor with the fire, so a restart of the runner does
not fire again on the same keys. A failed poll keeps the cursor.

#### Key names for `new_objects`

S3 lists keys in byte order, not in the order in which they arrive. The
trigger sees a new key only when the key sorts after the cursor. A key that
sorts before the cursor is never seen.

- Safe: keys that start with a UTC date and time in a fixed format, for
  example `2026-12-03T10:15:00Z-orders.csv` or `2026/12/03/10-15-orders.csv`.
  Each new key sorts after the old ones.
- Safe: keys that start with a counter that has a fixed number of digits, for
  example `000123-orders.csv`.
- Not safe: random names, user names, or numbers with no fixed width (`9.csv`
  sorts after `10.csv`).
- Not safe: two writers whose clocks are not the same. A key with an older
  time that arrives after the cursor has passed it is never seen.

An object that a writer replaces with the same key does not fire again.

### Example

```rust
constructor!(
    id = "fetch_orders",
    from = "cloacina-provider-s3@0.1.0",
    constructor = "get_object",
    runtime = "native",
    config = {
        region = "eu-west-1", bucket = "acme-data", prefix = "orders/", endpoint = "",
        key = "", output_dir = "/data/orders"
    },
);

#[trigger(
    on = "load_orders",
    poll_interval = "60s",
    from = "cloacina-provider-s3@0.1.0",
    constructor = "new_objects",
    runtime = "native",
    config = {
        region = "eu-west-1", bucket = "acme-data", prefix = "orders/", endpoint = "",
        start_after = "", max_keys = 100
    },
)]
pub struct NewOrders;
```

The Rust and Python consumers in `providers/cloacina-provider-s3/certify`
use each member.

### IAM permissions

| Member | Actions |
|---|---|
| `get_object`, `presign_get` | `s3:GetObject` |
| `put_object`, `presign_put` | `s3:PutObject` |
| `list`, `new_objects` | `s3:ListBucket` |
| `copy` | `s3:GetObject` on the source, `s3:PutObject` on the destination |
| `delete` | `s3:DeleteObject` |

A presigned URL can do only what the credentials that signed it can do.

To give these permissions to the agents of a tenant through an IAM role, see
[Give the Agents of a Tenant an AWS IAM
Role](../../how-to/service/give-the-agents-of-a-tenant-an-aws-iam-role/).

## `cloacina-provider-athena`

Use it to run an Athena query as a step of a workflow, and to start a
workflow when a query returns rows. The result of a query stays on S3: the
context gets its path, not its rows. To read the rows, add a `get_object`
node of `cloacina-provider-s3` after the query.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `run_query` | task | `region`, `endpoint`, `workgroup`, `database`, `output_location`, `query`, `timeout_secs` | `query_text` | `query_execution_id`, `state`, `data_scanned_bytes`, `result_location`, `result_bucket`, `result_key`, `object_key` |
| `query_returns_rows` | trigger | `region`, `endpoint`, `workgroup`, `database`, `output_location`, `query`, `timeout_secs` | none | the same as `run_query` |

Give each config field. Give an empty string for a text field that you do
not use.

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `region` | string | The AWS region. Empty: the default chain gives the region. |
| `endpoint` | string | The URL of the Athena endpoint. Empty: AWS, or `AWS_ENDPOINT_URL` when it is set. |
| `workgroup` | string | The Athena workgroup. Empty: `primary`. |
| `database` | string | The database of the query, in the Glue Data Catalog. Empty: the query names its tables with their database, or Athena uses `default`. |
| `output_location` | string | The S3 URI for the result, for example `s3://acme-athena/results/`. Empty: the output location of the workgroup. A query with no output location in the config or in the workgroup fails. |
| `query` | string | The SQL. `run_query`: empty, the query comes from the `query_text` param. `query_returns_rows`: required. |
| `timeout_secs` | integer | How long the member waits for the query, in seconds; 1 or more. |
| `query_text` | string, optional | `run_query`: the SQL of one run, when `query` is empty. |

The member uses a query that you set in the config, also when an earlier
task put `query_text` in the context.

### What `run_query` puts in the context

| Key | Value |
|---|---|
| `query_execution_id` | The id of the query in Athena. |
| `state` | `SUCCEEDED`. |
| `data_scanned_bytes` | The bytes that the query scanned. Athena charges by this number. |
| `result_location` | The S3 URI of the result file, for example `s3://acme-athena/results/<id>.csv`. |
| `result_bucket` | The bucket of the result file. |
| `result_key` | The key of the result file. |
| `object_key` | The same as `result_key`. |

`object_key` lets a `get_object` node with an empty `key` and an empty
`prefix` read the result. Set its `bucket` to the bucket of
`output_location`. The result of a `SELECT` is a CSV file with a header row.
A result over 1 MiB needs `output_dir` on `get_object`. Athena also writes a
`.csv.metadata` file beside the result.

### When `run_query` fails

The member asks Athena for the state of the query. The first request is
after 250 ms. Then the time between two requests doubles, to at most 2 s.

- A query that Athena refuses at the start, for example for a syntax error,
  fails the task with Athena's error.
- A query that ends `FAILED` or `CANCELLED` fails the task. The error gives
  the id of the query, its state and Athena's reason, for example
  `athena query <id> FAILED: TABLE_NOT_FOUND: ...`.
- When a query has not ended after `timeout_secs`, the member stops it. The
  task fails with `athena query <id> did not end in <n> s (state RUNNING); it was
  stopped`.

The task retries as its retry policy says. Each retry starts a new query.

### When `query_returns_rows` fires

Each poll runs the query, waits for it as `run_query` does, and reads the
first page of the result: the header row and one row.

1. A result with a row fires. The fire context has what `run_query` puts in
   the context.
2. A result with no row skips.
3. A query that fails, or that does not end in `timeout_secs`, fails the
   poll.

The trigger keeps no cursor. A query that returns rows fires on each poll.
Write the query so that it returns rows only when the workflow must run, for
example over the rows since the last run.

Each poll is one Athena query, and Athena charges for the data that each
query scans, also for a query that returns no rows. A trigger that polls a
large table every minute scans it 1440 times a day. Use a long
`poll_interval`, partitions, and a narrow `WHERE`.

### Example

```rust
constructor!(
    id = "daily_totals",
    from = "cloacina-provider-athena@0.1.0",
    constructor = "run_query",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", workgroup = "", database = "sales",
        output_location = "s3://acme-athena/results/",
        query = "SELECT day, sum(total) FROM orders GROUP BY day", timeout_secs = 600
    },
);

constructor!(
    id = "read_totals",
    from = "cloacina-provider-s3@0.1.0",
    constructor = "get_object",
    runtime = "native",
    config = {
        region = "eu-west-1", bucket = "acme-athena", prefix = "", endpoint = "",
        key = "", output_dir = "/data/athena"
    },
    dependencies = ["daily_totals"],
);

#[trigger(
    on = "load_late_orders",
    poll_interval = "1h",
    from = "cloacina-provider-athena@0.1.0",
    constructor = "query_returns_rows",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", workgroup = "", database = "sales",
        output_location = "s3://acme-athena/triggers/",
        query = "SELECT id FROM orders WHERE status = 'late' AND day = current_date",
        timeout_secs = 300
    },
)]
pub struct LateOrders;
```

The Rust and Python consumers in `providers/cloacina-provider-athena/certify`
use each member.

### IAM permissions

| Member | Actions |
|---|---|
| `run_query` | `athena:StartQueryExecution`, `athena:GetQueryExecution`, `athena:StopQueryExecution` |
| `query_returns_rows` | the actions of `run_query`, and `athena:GetQueryResults` |

The query also needs these permissions:

- The Glue Data Catalog actions for the tables that it reads, for example
  `glue:GetDatabase`, `glue:GetTable` and `glue:GetPartitions`.
- `s3:GetObject` and `s3:ListBucket` on the data.
- `s3:PutObject` and `s3:GetBucketLocation` on the output location. `query_returns_rows` reads
the result through Athena, so it also needs `s3:GetObject` on the output
location.

To give these permissions to the agents of a tenant through an IAM role, see
[Give the Agents of a Tenant an AWS IAM
Role](../../how-to/service/give-the-agents-of-a-tenant-an-aws-iam-role/).

## `cloacina-provider-glue`

Use it to keep tables in the Glue Data Catalog as steps of a workflow. It
makes databases and tables over S3, changes the columns of a table, and
adds and lists partitions. Its trigger starts a workflow when the schema of
a table changes. Athena,
Amazon EMR and Iceberg readers find the tables there. The provider covers
the Data Catalog only. It has no member for Glue jobs, crawlers or Glue
triggers.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `create_database` | task | `region`, `endpoint`, `catalog_id`, `database`, `description`, `location_uri` | none | `database`, `created` |
| `create_table` | task | `region`, `endpoint`, `catalog_id`, `database`, `table`, `columns`, `partition_keys`, `location`, `format`, `description` | `new_columns` | `created`, and the table keys |
| `update_table_schema` | task | `region`, `endpoint`, `catalog_id`, `database`, `table`, `columns` | `new_columns` | `previous_version_id`, `changed`, and the table keys |
| `get_table_schema` | task | `region`, `endpoint`, `catalog_id`, `database`, `table` | none | the table keys |
| `add_partitions` | task | `region`, `endpoint`, `catalog_id`, `database`, `table`, `partitions` | `partition_values` | `added`, `existing`, `added_count` |
| `list_partitions` | task | `region`, `endpoint`, `catalog_id`, `database`, `table`, `expression`, `max_partitions` | none | `partitions`, `partition_count` |
| `schema_changed` | trigger | `region`, `endpoint`, `catalog_id`, `database`, `table` | none | `previous_version_id`, and the table keys |

Give each config field. Give an empty string for a text field that you do
not use.

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `region` | string | The AWS region. Empty: the default chain gives the region. |
| `endpoint` | string | The URL of the Glue endpoint. Empty: AWS, or `AWS_ENDPOINT_URL` when it is set. |
| `catalog_id` | string | The catalog: the id of the AWS account that owns it. Empty: the catalog of the account of the credentials. |
| `database` | string | The database. |
| `table` | string | The table. Glue stores table names in lower case. |
| `description` | string | A description of the database or the table. Can be empty. |
| `location_uri` | string | The location of the database, for example `s3://acme-lake/sales/`. Can be empty. |
| `columns` | string | A JSON list of columns: `[{"name": "id", "type": "bigint", "comment": "the order"}]`. The comment can be left out. The type is a Hive type, for example `string`, `bigint`, `double`, `decimal(10,2)`, `timestamp` or `array<struct<sku:string,qty:int>>`. Empty: the `new_columns` param. |
| `partition_keys` | string | The partition keys, as a JSON list of columns, in order. Empty: the table has no partitions. |
| `location` | string | The S3 URI of the data of the table, for example `s3://acme-lake/sales/orders/`. |
| `format` | string | `parquet`, `csv`, `json` or `orc`. |
| `partitions` | string | The partitions to add, as a JSON list with one list of values per partition: `[["2026-12-03", "eu"]]`. Each list gives one value per partition key, in key order. Empty: the `partition_values` param. |
| `expression` | string | A Glue partition filter, for example `day >= '2026-12-01' AND region = 'eu'`. Empty: all partitions. |
| `max_partitions` | integer | The most partitions that `list_partitions` puts in the context: 1 to 100000. |
| `new_columns` | list of columns, optional | `create_table` and `update_table_schema`: the columns of one run, when `columns` is empty. The same shape as `columns`. |
| `partition_values` | list of lists of strings, optional | `add_partitions`: the partitions of one run, when `partitions` is empty. |

A value that you set in the config wins over the param in the context.

### The table keys

`create_table`, `update_table_schema`, `get_table_schema` and the fire
context of `schema_changed` put these keys in the context:

| Key | Value |
|---|---|
| `database` | The database. |
| `table` | The table. |
| `version_id` | Glue's version id of the table, for example `"3"`. Each update of the table makes a new version. |
| `columns` | The columns: a list of `{"name", "type", "comment"}`. A column with no comment has no `comment` key. |
| `partition_keys` | The partition keys, in the same shape. |
| `location` | The S3 URI of the data. |
| `format` | `parquet`, `csv`, `json` or `orc`. Empty for a table in another format, for example one that another tool made. |

`columns` is the shape of the `new_columns` param. To change the columns
from a task:

1. Read them with `get_table_schema`.
2. In a task, change the list and put it in the context as `new_columns`.
3. Run `update_table_schema` with an empty `columns`.

### Databases and tables

`create_database` and `create_table` succeed when the database or the table
is there already with the same settings. Then `created` is `false`. A
database with another `description` or `location_uri` fails the task. A
table with other columns, partition keys, location or format fails the task.
The members compare names and types without case. They do not compare
comments.

`create_table` makes an external table (`EXTERNAL_TABLE`). The format sets
the input format, the output format and the SerDe that Athena reads, and
the table parameter `classification`:

| `format` | SerDe |
|---|---|
| `parquet` | `org.apache.hadoop.hive.ql.io.parquet.serde.ParquetHiveSerDe` |
| `csv` | `org.apache.hadoop.hive.serde2.lazy.LazySimpleSerDe`, fields split by a comma, no header row |
| `json` | `org.openx.data.jsonserde.JsonSerDe`, one JSON object a line |
| `orc` | `org.apache.hadoop.hive.ql.io.orc.OrcSerde` |

The member does not write data to S3 and does not check that the location
exists.

### Changing the schema

`update_table_schema` replaces the list of columns of a table. The partition
keys, the location, the format and the table parameters stay. To add a
column, give the old columns and the new one. Glue keeps the old version of
the table.

- The member reads the table, then updates it with the version that it read.
  When another tool changes the table between the two calls, Glue refuses
  the update, and the task fails. A retry reads the table again.
- When the table has these columns already (names, types and comments), the
  member makes no new version, and `changed` is `false`.
- A column with the name of a partition key fails the task.
- Partitions keep the columns that they had when the member added them.
  Athena reads the columns of the table.

### Partitions

`add_partitions` adds partitions in calls of 100. Each partition gets the
storage settings of the table and the location
`<table location>/<key>=<value>/...`, for example
`s3://acme-lake/sales/orders/day=2026-12-03/region=eu/`. Write the data of a
partition there. A partition that is there already is not an error: it is
in `existing`. A list of values with the wrong length fails the task before
any call.

`list_partitions` puts `partitions` in the context: a list of
`{"values": [...], "location": "s3://..."}`, in Glue's order. When more
partitions than `max_partitions` match, the task fails: the list is not cut.
Narrow `expression`, or raise `max_partitions`.

### When `schema_changed` fires

The trigger reads the table on each poll. Its cursor holds the version id
that it saw last and a hash of the schema of that version:
`{"version_id": "4", "schema": "<16 hex digits>"}`. The schema is the names
and types of the columns and of the partition keys, in order. Comments are
not part of it.

1. The first poll (no cursor) stores the version of the table and does not
   fire. The schema that the table has when the trigger starts is not a
   change.
2. The same version: the poll skips.
3. A new version with the same schema, for example a new description: the
   poll stores the new version and skips.
4. A new version with another schema: the poll stores the new version and
   fires. The fire context has the table keys of the new version, and
   `previous_version_id`.

The trigger compares the version that it saw last with the current version.
Two changes between two polls fire once. A table that is not there fails the
poll, and the cursor stays.

The runner keeps the cursor with the schedule of the trigger. After a
restart, the trigger does not fire again for a version that has fired. To fire on the
schema that the table has now, clear the cursor of the trigger.

### Example

```rust
constructor!(
    id = "orders_table",
    from = "cloacina-provider-glue@0.1.0",
    constructor = "create_table",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", catalog_id = "", database = "sales",
        table = "orders",
        columns = r#"[{"name": "id", "type": "bigint"}, {"name": "total", "type": "decimal(10,2)"}]"#,
        partition_keys = r#"[{"name": "day", "type": "string"}]"#,
        location = "s3://acme-lake/sales/orders/", format = "parquet", description = ""
    },
);

#[trigger(
    on = "rebuild_reports",
    poll_interval = "10m",
    from = "cloacina-provider-glue@0.1.0",
    constructor = "schema_changed",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", catalog_id = "", database = "sales",
        table = "orders"
    },
)]
pub struct OrdersSchemaChanged;
```

The Rust and Python consumers in `providers/cloacina-provider-glue/certify`
use each member.

### IAM permissions

| Member | Actions |
|---|---|
| `create_database` | `glue:CreateDatabase`, `glue:GetDatabase` |
| `create_table` | `glue:CreateTable`, `glue:GetTable` |
| `update_table_schema` | `glue:GetTable`, `glue:UpdateTable` |
| `get_table_schema` | `glue:GetTable` |
| `add_partitions` | `glue:GetTable`, `glue:BatchCreatePartition` |
| `list_partitions` | `glue:GetPartitions` |
| `schema_changed` | `glue:GetTable` |

Give the actions on the catalog, the database and the table, for example
`arn:aws:glue:eu-west-1:111122223333:table/sales/orders`.

When Lake Formation manages the catalog, the role also needs these Lake
Formation rights:

- `CREATE_DATABASE` on the catalog.
- `CREATE_TABLE` on the database.
- `ALTER` and `DESCRIBE` on the table. Without them, Glue refuses
the call with `AccessDeniedException`.

To give these permissions to the agents of a tenant through an IAM role, see
[Give the Agents of a Tenant an AWS IAM
Role](../../how-to/service/give-the-agents-of-a-tenant-an-aws-iam-role/).

## `cloacina-provider-iceberg`

Use it to follow Apache Iceberg tables in the Glue Data Catalog, and to
append rows to them. It lists the snapshots of a table. It appends rows to a
table and commits the snapshot, with no query engine. Its trigger starts a
workflow when the table gets a new snapshot: a commit of an append, an
overwrite or a delete.

The only write is the append of `append_rows`. The provider does not make,
change or delete tables, and it does not delete rows. It uses tables in the
Glue catalog only. It has no REST catalog.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `list_snapshots` | task | `region`, `endpoint`, `catalog_id`, `warehouse`, `database`, `table`, `max_snapshots` | none | `database`, `table`, `snapshots`, `snapshot_count`, `current_snapshot_id`, `metadata_location` |
| `append_rows` | task | `region`, `endpoint`, `catalog_id`, `warehouse`, `database`, `table` | `rows`, `append_key` | `database`, `table`, `snapshot_id`, `row_count`, `committed`, `data_files`, `metadata_location` |
| `new_snapshot` | trigger | `region`, `endpoint`, `catalog_id`, `warehouse`, `database`, `table` | none | `database`, `table`, the snapshot keys of the current snapshot, `previous_snapshot_id`, `new_snapshot_ids` |

Give each config field. Give an empty string for a text field that you do
not use.

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `region` | string | The AWS region. Empty: the default chain gives the region. |
| `endpoint` | string | The URL of the Glue and S3 endpoint. Empty: AWS, or `AWS_ENDPOINT_URL` when it is set. With an endpoint, S3 is reached in path style (`https://host/bucket/key`). |
| `catalog_id` | string | The catalog: the id of the AWS account that owns it. Empty: the catalog of the account of the credentials. |
| `warehouse` | string | The warehouse of the catalog, for example `s3://acme-lake/warehouse`. The members do not use it: `append_rows` writes below the location of the table. Can be empty. |
| `database` | string | The Glue database of the table. |
| `table` | string | The table. |
| `max_snapshots` | integer | The most snapshots that `list_snapshots` puts in the context: 1 to 100000. |
| `rows` | array of objects | `append_rows`: the rows to append. Each row is an object from column name to value. |
| `append_key` | string, optional | `append_rows`: a key for this run. See [The retry contract](#the-retry-contract). |

The table must be an Iceberg table in Glue: the table parameter
`table_type` is `ICEBERG`, and `metadata_location` names its metadata file
on S3. Spark, Athena, Amazon EMR, Trino and PyIceberg make tables like that
with a Glue catalog. The members read the metadata file from S3 with the
same credentials.

The params come from the context.

### The snapshot keys

`list_snapshots` gives a list of snapshots. Each one has these keys. The
fire context of `new_snapshot` has them for the current snapshot.

| Key | Value |
|---|---|
| `snapshot_id` | The id of the snapshot: a 64-bit integer. Ids are random, so they do not give the order. |
| `parent_snapshot_id` | The snapshot before it, or `null` for the first one. |
| `sequence_number` | The number of the commit. It goes up with each commit. In a table of format version 1 it is 0. |
| `timestamp_ms` | The time of the commit, in milliseconds since the Unix epoch. |
| `timestamp` | The same time in RFC 3339, UTC, for example `2026-12-03T13:53:31.186Z`. |
| `operation` | `append`, `replace`, `overwrite` or `delete`. |
| `summary` | The summary that the writer stored, as strings: for example `added-records`, `added-data-files`, `total-records`, `total-data-files`. |

### `list_snapshots`

The member puts the snapshots of the table in the context, oldest first, in
the order of the commits: by sequence number, then by time. The snapshots
that the table has expired are not in the list. `current_snapshot_id` is
the snapshot that readers of the table see, or `null` for a table with no
snapshot. `metadata_location` is the metadata file that the member read.

When the table has more snapshots than `max_snapshots`, the task fails: the
list is not cut. Raise `max_snapshots`, or expire old snapshots.

When the table or the database is not there, the task fails. The message
names both, for example ``iceberg table `sales`.`orders` is not in the Glue
catalog``.

### `append_rows`

The member appends the rows in `rows` to the table. It does these steps:

1. It reads the table from the Glue catalog and its metadata file from S3.
2. It writes the rows to one Parquet data file below the `data/` folder of
   the table. The name of the file starts with `cloacina-`.
3. It commits one snapshot with the operation `append`. For this, it
   writes the manifest files and a new metadata file. Then it changes the
   Glue table to the new metadata file.

Athena and other query engines take no part. A query engine that uses the
same Glue catalog reads the rows after the commit.

Each row is an object from column name to value:

```json
[
  {"id": 1, "name": "Robin", "day": "2026-12-06", "paid": true},
  {"id": 2}
]
```

| Column type | JSON value |
|---|---|
| `boolean` | `true` or `false` |
| `int`, `long` | An integer in the range of the type. |
| `float`, `double` | A number. |
| `string` | A string. |
| `date` | A string, for example `"2026-12-06"`. |
| `timestamp` | A string with no time zone, for example `"2026-12-06T10:15:00.5"`. |
| `timestamptz` | An RFC 3339 string, for example `"2026-12-06T10:15:00Z"` or `"2026-12-06T11:15:00+01:00"`. |

A row can leave out an optional column, or give `null` for it. The task
fails, and writes no file, when:

- a row is not an object,
- a row has a key that is not a column of the table,
- a required column has no value,
- a value does not have the type of its column,
- the table has partitions,
- the table has a column of a type that is not in the list. Examples are
  `decimal`, `binary`, `uuid`, `time`, a struct, a list and a map.

The error message names the row (the first row is row 0) and the column.

The member holds all rows in memory and the rows come from the context, so
use it for small appends. To load a large file, use a query engine.

| Context key | Value |
|---|---|
| `snapshot_id` | The snapshot that has the rows. `null` only when `rows` is empty and the table has no snapshot. |
| `row_count` | The number of rows in `rows`. |
| `committed` | `true`: this run committed the snapshot. `false`: this run committed nothing, because `rows` is empty or because a snapshot with the same `append_key` was there. |
| `data_files` | The S3 paths of the data files that this run wrote: one path, or none. |
| `metadata_location` | The metadata file of the table after the run. |

When `rows` is an empty list, the member writes no file and commits no
snapshot.

### The retry contract

An append with no `append_key` is not idempotent. A task attempt can
commit its snapshot and then fail: for example, the agent stops before it
saves the result. The next attempt then commits the same rows again. An
Athena `INSERT` has the same risk.

To prevent this, put an `append_key` in the context. The key is a string
that is the same for each attempt of a run and different for each run. An
example is the id of the source batch. The member then does this:

1. It writes the key into the summary of the snapshot, as
   `cloacina.append-key`.
2. Before it writes a file, it looks for the key in the snapshots of the
   table. When a snapshot has the key, the member commits nothing. It gives
   the id of that snapshot with `committed` set to `false`.

Two limits apply. The member finds the key only while the table keeps the
snapshot. After a maintenance job expires the snapshot, a later attempt
with that key appends the rows again. Two attempts with the same key that
run at the same time can each commit.

### When two writers commit together

Each commit of an Iceberg table replaces the metadata file of the table.
The Glue catalog accepts a commit only when the table has not changed since
the writer read it. When a different writer commits first, the member reads
the table again and tries its commit on the new state. The rows of the two
writers are then in two snapshots, one after the other. The table
properties `commit.retry.num-retries` (default 4), `commit.retry.min-wait-ms`,
`commit.retry.max-wait-ms` and `commit.retry.total-timeout-ms` set the
number of tries and the time between them.

When each try loses, the task fails. The message contains `commit
conflict`, the database and the table. Then:

- The table has no snapshot of this run. Readers do not see its rows.
- The data file of this run stays in S3, and no snapshot points to it. The
  message gives its path. The manifest files and metadata files of the
  tries that lost stay in S3 also.
- It is safe to run the task again. A new attempt writes a new data file.

When the commit fails for a different reason (for example, the network
stops during the call to Glue), the message does not say `commit conflict`.
The member then does not know if the snapshot is in the table. Use an
`append_key`, so that a new attempt does not append the rows again.

The member does not delete files. To remove the files that no snapshot
points to, use the orphan file removal of a query engine (for example the
Spark procedure `remove_orphan_files`).

### When `new_snapshot` fires

The trigger reads the table on each poll. Its cursor holds the snapshot that
it saw last:
`{"snapshot_id": 123, "sequence_number": 4, "timestamp_ms": 1796306011186}`.

1. The first poll (no cursor) stores the current snapshot and does not fire.
   The snapshots that the table has when the trigger starts are not new. A
   table with no snapshot stores `"snapshot_id": null`, and its first
   snapshot fires.
2. The same current snapshot: the poll skips.
3. A current snapshot that comes after the stored one: the poll stores it
   and fires. "After" is a higher sequence number. In a table of format
   version 1, it is a later time.
4. A current snapshot that comes before the stored one (a rollback): the
   poll stores it and skips. The next commit gets a higher sequence number
   and fires.

Commits between two polls fire once, for the current snapshot.
`new_snapshot_ids` lists each snapshot after the cursor, oldest first, the
current one last. `previous_snapshot_id` is the snapshot of the cursor
(`null` when the table had none). A table that is not there fails the poll,
and the cursor stays.

The runner keeps the cursor with the schedule of the trigger. After a
restart, the trigger does not fire again for a snapshot that has fired. To
fire on the current snapshot again, clear the cursor of the trigger.

### Example

```rust
constructor!(
    id = "orders_history",
    from = "cloacina-provider-iceberg@0.2.0",
    constructor = "list_snapshots",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", catalog_id = "", warehouse = "",
        database = "sales", table = "orders", max_snapshots = 1000
    },
);

#[trigger(
    on = "refresh_orders_report",
    poll_interval = "5m",
    from = "cloacina-provider-iceberg@0.2.0",
    constructor = "new_snapshot",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", catalog_id = "", warehouse = "",
        database = "sales", table = "orders"
    },
)]
pub struct OrdersCommitted;

// An earlier task puts `rows` and `append_key` in the context.
constructor!(
    id = "append_orders",
    from = "cloacina-provider-iceberg@0.2.0",
    constructor = "append_rows",
    runtime = "native",
    config = {
        region = "eu-west-1", endpoint = "", catalog_id = "", warehouse = "",
        database = "sales", table = "orders"
    },
);
```

The Rust consumer in `providers/cloacina-provider-iceberg/certify` uses each
member. The Python consumer there uses `list_snapshots` and `new_snapshot`.

### IAM permissions

| Member | Actions |
|---|---|
| `list_snapshots` | `glue:GetTable`, and `s3:GetObject` on the metadata files of the table |
| `new_snapshot` | `glue:GetTable`, and `s3:GetObject` on the metadata files of the table |
| `append_rows` | `glue:GetTable` and `glue:UpdateTable`; `s3:GetObject` on the metadata files of the table; `s3:PutObject` on the `data/` and `metadata/` folders of the table |

Give `glue:GetTable` on the catalog, the database and the table, for example
`arn:aws:glue:eu-west-1:111122223333:table/sales/orders`. Give
`s3:GetObject` on the `metadata/` folder under the location of the table,
for example `arn:aws:s3:::acme-lake/warehouse/sales.db/orders/metadata/*`.
When Lake Formation manages the catalog, the role also needs `DESCRIBE` on
the table.

For `append_rows`, give `glue:UpdateTable` on the same three resources.
Give `s3:PutObject` on the location of the table, for example
`arn:aws:s3:::acme-lake/warehouse/sales.db/orders/*`. The member does not
list or delete objects. When Lake Formation manages the catalog, the role
also needs `ALTER` on the table.

The provider is native, so a `grants` entry on the node does not limit it.
The IAM role is the limit.

To give these permissions to the agents of a tenant through an IAM role, see
[Give the Agents of a Tenant an AWS IAM
Role](../../how-to/service/give-the-agents-of-a-tenant-an-aws-iam-role/).
