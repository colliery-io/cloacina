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
4. The container or instance metadata of ECS or EC2.

The build of the providers has no AWS SSO and no `credential_process`. A
profile that uses one of them gives no credentials.

On Kubernetes, give the agents of a tenant an IAM role through workload
identity. Or put the variables of source 1 in the `cloacina-tenant-env`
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
| `new_objects` | trigger | `region`, `bucket`, `prefix`, `endpoint`, `start_after`, `max_keys` | none | `keys`, `key_count`, `bucket` |

Give each config field. Give an empty string for a text field that you do
not use.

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
| `start_after` | string | `new_objects`: with no cursor, the trigger starts after this key (relative to `prefix`). Empty: the trigger starts at the first key. |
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
  one full role session. Keep `expires_secs` short, or sign with the keys of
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
`start_after`, the first poll fires on the keys that are under `prefix` now.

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
