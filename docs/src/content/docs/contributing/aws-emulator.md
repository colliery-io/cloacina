---
title: "The AWS Emulator for Provider Tests"
description: "How to start and stop the AWS Emulator, point a test at it, and change the pinned release."
sidebar:
  order: 64
---

The AWS providers (`s3`, `glue`, `athena` and `iceberg`) test against [AWS Emulator](https://github.com/aws/aws-emulator). The emulator serves the AWS APIs on your computer. The tests use no AWS account.

AWS publishes no image of the emulator. The file `providers/aws-emulator/Dockerfile` makes one. It installs one signed release of the emulator's Linux package on Amazon Linux 2023. The Dockerfile pins the release by version and sha256, and the base image by digest.

## Before you start

- Docker must run on your computer.
- Port 9297 must be free.

## Start the emulator

Run this command:

```bash
angreal aws-emulator up
```

The task does these steps:

1. It checks that no other Docker project uses port 9297, the container name `cloacina-aws-emulator`, the network `cloacina-aws-emulator`, or a volume of the emulator. If one of them is in use, the task stops and starts nothing.
2. It builds the image `cloacina-aws-emulator:local`.
3. It starts the compose project `cloacina-aws-emulator`. The emulator listens on `https://127.0.0.1:9297` only.
4. It waits until S3, Glue, Athena and STS answer.
5. It prints the variables for your tests.

The emulator keeps its resources in memory. When it stops, it deletes the resources.

The `angreal services` commands do not start or stop the emulator.

## Point a test at the emulator

Run `angreal aws-emulator env` to see the variables. Set them in the shell that runs the test:

| Variable | Value |
|---|---|
| `AWS_ENDPOINT_URL` | `https://127.0.0.1:9297`. A test uses only this variable to find the emulator. |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | Fixed test values. The emulator runs with `--auth off` and does not check them. |
| `AWS_REGION` | `us-east-1` |
| `SSL_CERT_FILE` | `target/aws-emulator/9297/ca.pem`. The emulator makes a new certificate each time it starts. The AWS SDK for Rust reads it from this variable. |

Use `127.0.0.1` in the endpoint, not `localhost`. Then the SDK puts the S3 bucket name in the path. The emulator does not accept a bucket name in the host name.

A test that needs the emulator must skip when the environment has no `AWS_ENDPOINT_URL`, or when the emulator does not answer. It must tell why it skipped.

## Run the smoke test

Run this command:

```bash
angreal aws-emulator smoke
```

The smoke test is in `providers/aws-emulator/smoke`. It uses the AWS SDK for Rust. It calls STS, makes an S3 bucket, and puts and gets an object. It makes a Glue database and starts an Athena query. Lines that start with `info` show other calls that the providers need. These lines do not make the test fail.

## Stop the emulator

Run this command:

```bash
angreal aws-emulator down
```

The task stops the emulator and removes its container and network. It does not touch other containers.

## In CI

The workflow `.github/workflows/aws-emulator.yml` starts the image of the same Dockerfile on Linux. CI builds the image one time for each version of the Dockerfile and keeps it in the registry (see [Prebuilt CI images](../ci/#prebuilt-ci-images)). The step that takes it sets `CLOACINA_AWS_EMULATOR_PREBUILT`, and `angreal aws-emulator up` then builds nothing.

The workflow is in the heavy tier of `ci.yml` (see [CI and the Merge Queue](../ci/)). It has four jobs that run at the same time. Each job starts its own emulator with `angreal aws-emulator up`:

| Job | What it runs |
|---|---|
| `AWS Emulator (s3)` | `angreal aws-emulator smoke`, the check of the build cache sccache, and the tests and the certify harness of the S3 provider |
| `AWS Emulator (athena-glue)` | The tests and the certify harnesses of the Athena provider and the Glue provider |
| `AWS Emulator (iceberg)` | The tests and the certify harness of the Iceberg provider |
| `AWS Emulator (standing)` | The AWS fixture of the standing workload, directly and through the relay |

A step for one job names the job in its `if`. The workflow sets `CLOACINA_AWS_EMULATOR_REQUIRED`. Then the smoke test fails when the emulator does not answer.

## Change the pinned release

1. Find the release on the [releases page](https://github.com/aws/aws-emulator/releases). Read its fidelity scores for S3, Glue, Athena and STS.
2. Download the x86_64 and aarch64 RPM packages and their `.sig` files from `https://downloads.aws.com/aws-emulator/packages/aws-emulator/LTS/`.
3. Verify each signature with `gpg --verify`. The key fingerprint must be `98BC F336 A3BE 53B7 34E9 67C5 2E5B F49B D940 F624`.
4. In `providers/aws-emulator/Dockerfile`, change `EMULATOR_VERSION` and the two sha256 values.
5. Run `angreal aws-emulator up` and `angreal aws-emulator smoke`.

The SDK version can matter too. `aws-sdk-athena` 1.134.0 and later send a request format that the emulator 1.0.1031 does not accept. The smoke test pins `aws-sdk-athena` to 1.133.0. Move this pin when you move the emulator release.
