"""The Python consumer of cloacina-provider-s3 (CLOACINA-T-1339).

    put_report (put_object) -> get_report (get_object) -> read_report (Python)
      -> copy_report (copy) -> list_reports (list) -> share_report (presign_get)
      -> presign_upload (presign_put) -> delete_copy (delete)
    new_reports (new_objects) runs this workflow when a key arrives under
    `reports/`

The bucket comes from `S3_CONSUMER_BUCKET`, so a test can point the package
at its own bucket. The credentials, the region and the endpoint come from
the AWS SDK's default chain (for example `AWS_ENDPOINT_URL`).
"""
from __future__ import annotations

import os

import cloaca

BUCKET = os.environ.get("S3_CONSUMER_BUCKET", "s3-consumer")
FROM = "cloacina-provider-s3@0.1.0"
WHERE = {"region": "", "bucket": BUCKET, "prefix": "reports/", "endpoint": ""}

cloaca.constructor(
    id="put_report",
    from_=FROM,
    constructor="put_object",
    runtime="native",
    config={**WHERE, "key": "daily.txt", "content_type": "text/plain"},
)

cloaca.constructor(
    id="get_report",
    from_=FROM,
    constructor="get_object",
    runtime="native",
    config={**WHERE, "key": "daily.txt", "output_dir": ""},
    dependencies=["put_report"],
)


@cloaca.task(dependencies=["get_report"])
def read_report(context):
    context.set("report_text", context.get("body"))
    return context


cloaca.constructor(
    id="copy_report",
    from_=FROM,
    constructor="copy",
    runtime="native",
    config={**WHERE, "source_key": "daily.txt", "dest_key": "archive/daily.txt", "dest_bucket": ""},
    dependencies=["read_report"],
)

cloaca.constructor(
    id="list_reports",
    from_=FROM,
    constructor="list",
    runtime="native",
    config={**WHERE, "max_keys": 100},
    dependencies=["copy_report"],
)

cloaca.constructor(
    id="share_report",
    from_=FROM,
    constructor="presign_get",
    runtime="native",
    config={**WHERE, "key": "daily.txt", "expires_secs": 900},
    dependencies=["list_reports"],
)

cloaca.constructor(
    id="presign_upload",
    from_=FROM,
    constructor="presign_put",
    runtime="native",
    config={**WHERE, "key": "uploads/next.txt", "expires_secs": 900},
    dependencies=["share_report"],
)

cloaca.constructor(
    id="delete_copy",
    from_=FROM,
    constructor="delete",
    runtime="native",
    config={**WHERE, "key": "archive/daily.txt"},
    dependencies=["presign_upload"],
)


@cloaca.trigger(
    name="new_reports",
    on="s3_consumer",
    poll_interval="30s",
    from_=FROM,
    constructor="new_objects",
    runtime="native",
    config={**WHERE, "start_after": "", "fire_on_existing": True, "max_keys": 100},
)
def new_reports():
    """Not called: the provider member polls."""
