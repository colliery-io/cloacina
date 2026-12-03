---
title: "Give the Agents of a Tenant an AWS IAM Role"
description: "Let the AWS providers on the agents of one tenant use an IAM role through workload identity on Amazon EKS, or use keys in the tenant Secret"
sidebar:
  order: 58
---

This page tells you how to give the agents of one tenant an AWS IAM role.
Then the [AWS providers](../../../reference/aws-providers/) (`s3`, `athena`,
`glue`) run with the permissions of that role. The agents get the role
through workload identity on Amazon EKS. Outside Kubernetes, or with no
role, the agents use keys from the `cloacina-tenant-env` Secret or from their
environment.

Cloacina has no AWS code for this. You use the generic identity settings of
an agent pool. See
[Give a pool a cloud identity](../deploy-an-execution-agent-fleet/#give-a-pool-a-cloud-identity).

## Who does what

| Step | Who |
|---|---|
| Create the IAM role, its trust policy and its permissions. | The deployment team, in AWS. Cloacina does not create or change IAM roles. |
| Connect the role to a ServiceAccount: an IAM OIDC provider for the cluster (IAM roles for service accounts), or a pod identity association (EKS Pod Identity). | The deployment team, in AWS. |
| Set the ServiceAccount, its annotations and the egress rules of the pool. | A platform admin, with `cloacinactl tenant pool set` or `PUT /v1/tenants/{tenant}/pools/{pool}`. |
| Create the ServiceAccount in the namespace of the tenant, and run the agents of the pool as it. | The Kubernetes actuator of the server. |
| Get credentials for the role and sign the AWS calls. | The AWS SDK in each provider, on the agent. |

## Prerequisites

- The Kubernetes actuator is on (`fleet.actuator=kubernetes`). See
  [Kubernetes actuator](../deploy-an-execution-agent-fleet/#kubernetes-actuator-production).
- An Amazon EKS cluster.
- A platform admin API key.
- The name of the namespace of the tenant. It is `cloacina-tenant-` and the
  tenant id in lower case, with each run of other characters changed to `-`.
  The tenant `acme` has the namespace `cloacina-tenant-acme`.

The examples on this page use the tenant `acme`, the ServiceAccount
`acme-data`, the AWS account `111122223333` and the region `eu-west-1`.
Use your own values.

## How a provider finds its credentials

Each AWS provider member uses the default credential chain of the AWS SDK for
Rust. The chain tries these sources in this order. It uses the first source
that gives credentials:

1. The variables `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and
   `AWS_SESSION_TOKEN`.
2. The shared files `~/.aws/config` and `~/.aws/credentials`.
3. A web identity token: `AWS_ROLE_ARN` and `AWS_WEB_IDENTITY_TOKEN_FILE`.
   IAM roles for service accounts sets these two variables.
4. A container credentials endpoint: `AWS_CONTAINER_CREDENTIALS_FULL_URI`
   and `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`. EKS Pod Identity sets
   these two variables.
5. The instance metadata of EC2.

Thus the variables come before workload identity. When the
`cloacina-tenant-env` Secret of a tenant has `AWS_ACCESS_KEY_ID`, the
providers use those keys, and not the role. To use the role, remove the AWS
keys from the Secret.

See [Credentials](../../../reference/aws-providers/#credentials) for the
sources that the build of the providers does not include.

## IAM roles for service accounts

An annotation on the ServiceAccount names the role. A webhook of EKS adds a
token file and the variables `AWS_ROLE_ARN` and `AWS_WEB_IDENTITY_TOKEN_FILE`
to each pod that uses the ServiceAccount.

1. In AWS, the deployment team creates the role. Its trust policy lets the
   OIDC provider of the cluster assume the role for the ServiceAccount
   `acme-data` in the namespace `cloacina-tenant-acme`. The AWS
   documentation gives this form:

   ```json
   {
     "Version": "2012-10-17",
     "Statement": [
       {
         "Effect": "Allow",
         "Principal": {
           "Federated": "arn:aws:iam::111122223333:oidc-provider/oidc.eks.eu-west-1.amazonaws.com/id/EXAMPLED539D4633E53DE1B71EXAMPLE"
         },
         "Action": "sts:AssumeRoleWithWebIdentity",
         "Condition": {
           "StringEquals": {
             "oidc.eks.eu-west-1.amazonaws.com/id/EXAMPLED539D4633E53DE1B71EXAMPLE:sub": "system:serviceaccount:cloacina-tenant-acme:acme-data",
             "oidc.eks.eu-west-1.amazonaws.com/id/EXAMPLED539D4633E53DE1B71EXAMPLE:aud": "sts.amazonaws.com"
           }
         }
       }
     ]
   }
   ```

   The cluster must have an IAM OIDC provider. For these steps, see
   [IAM roles for service accounts](https://docs.aws.amazon.com/eks/latest/userguide/iam-roles-for-service-accounts.html)
   in the Amazon EKS User Guide.

2. The deployment team gives the role the permissions of the members that
   the tenant uses. Each provider section of
   [AWS Providers](../../../reference/aws-providers/) has a table of IAM
   permissions.

3. A platform admin sets the ServiceAccount, the annotation and the egress
   rules on each pool of the tenant that runs AWS members:

   ```bash
   cloacinactl tenant pool set acme default \
     --service-account acme-data \
     --service-account-annotation eks.amazonaws.com/role-arn=arn:aws:iam::111122223333:role/acme-data \
     --egress 198.51.100.0/24=443
   ```

   The HTTP form:

   ```bash
   curl -X PUT -H "Authorization: Bearer $ADMIN_KEY" \
     -H "Content-Type: application/json" \
     http://cloacina-server:8080/v1/tenants/acme/pools/default \
     -d '{
       "service_account_name": "acme-data",
       "service_account_annotations": {
         "eks.amazonaws.com/role-arn": "arn:aws:iam::111122223333:role/acme-data"
       },
       "extra_egress": [{"cidr": "198.51.100.0/24", "ports": [{"port": 443}]}]
     }'
   ```

   `set` and `PUT` replace all settings of the pool. Give the resources of
   the pool in the same command.

4. Let the pods start again. A change of the annotations of a ServiceAccount
   does not restart pods, and the webhook acts only when a pod starts. A new
   `--service-account` changes the pod template, and Kubernetes rolls the
   agents of the pool. After a change of the annotation only, delete the
   pods of the pool, or run
   `kubectl -n cloacina-tenant-acme rollout restart deployment`.

## EKS Pod Identity

A pod identity association in AWS connects the role to the namespace and the
ServiceAccount. The ServiceAccount needs no annotation. EKS adds a token file
and the variables `AWS_CONTAINER_CREDENTIALS_FULL_URI` and
`AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` to each pod that uses the
ServiceAccount. The pod gets its credentials from the EKS Pod Identity Agent
on its node.

1. In AWS, the deployment team creates the role. The AWS documentation gives
   this trust policy:

   ```json
   {
     "Version": "2012-10-17",
     "Statement": [
       {
         "Effect": "Allow",
         "Principal": {
           "Service": "pods.eks.amazonaws.com"
         },
         "Action": [
           "sts:AssumeRole",
           "sts:TagSession"
         ]
       }
     ]
   }
   ```

2. The deployment team installs the EKS Pod Identity Agent add-on. Then it
   makes a pod identity association for the cluster, the namespace
   `cloacina-tenant-acme`, the ServiceAccount `acme-data` and the role. For
   these steps, see
   [EKS Pod Identity](https://docs.aws.amazon.com/eks/latest/userguide/pod-identities.html)
   in the Amazon EKS User Guide.

3. The deployment team gives the role the permissions of the members that
   the tenant uses (see step 2 of [IAM roles for service accounts](#iam-roles-for-service-accounts)).

4. A platform admin sets the ServiceAccount and the egress rules on each
   pool of the tenant that runs AWS members:

   ```bash
   cloacinactl tenant pool set acme default \
     --service-account acme-data \
     --egress 169.254.170.23/32=80 \
     --egress 198.51.100.0/24=443
   ```

   `169.254.170.23` is the address of the EKS Pod Identity Agent on the node.
   The network plugin of the cluster decides how an egress rule applies to an
   address on the node. Follow the documentation of the plugin.

5. Let the pods start again, as in step 4 of
   [IAM roles for service accounts](#iam-roles-for-service-accounts). EKS
   reads the association when a pod starts.

## Egress

A managed agent can reach only the cluster DNS and the server. Add egress
rules for the AWS endpoints that the agents call, on port 443:

- The AWS STS endpoint (IAM roles for service accounts). There the pod
  changes its token for credentials.
- The endpoints of the services that the members call, for example S3,
  Athena and Glue.

`198.51.100.0/24` in the examples is a placeholder. The rules are CIDR
blocks, not host names. Use the published IP ranges of AWS for the region,
or VPC endpoints in your network. A missing rule gives a network timeout.

## Without workload identity: the tenant Secret

Outside Kubernetes, or when the tenant has no role, give the agents keys in
variables. On Kubernetes, put them in the `cloacina-tenant-env` Secret in
the namespace of the tenant:

```bash
kubectl -n cloacina-tenant-acme create secret generic cloacina-tenant-env \
  --from-literal=AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE \
  --from-literal=AWS_SECRET_ACCESS_KEY='…' \
  --from-literal=AWS_REGION=eu-west-1
```

Each agent of the tenant gets each key of the Secret as a variable. Then
restart the agents of the tenant. See
[Give the agents of a tenant their provider credentials](../deploy-an-execution-agent-fleet/#give-the-agents-of-a-tenant-their-provider-credentials).

For an agent that you start yourself, set the same variables in the
environment of the `cloacina-agent` process.

## The region

Workload identity gives credentials, not the region of the calls. Set
`region` in the config of each member. Or, with an empty `region`, set
`AWS_REGION` in the `cloacina-tenant-env` Secret.

## Presigned URLs and the role session

`presign_get` and `presign_put` of `cloacina-provider-s3` sign a URL with the
credentials of the member. A role gives temporary credentials. A URL that a
member signs with them stops working when the role session ends, also when
`expires_secs` is longer. Thus a URL expires no later than the role session.
The SDK gets new credentials before the old ones expire, so a URL can have
less time than one full session. See
[Presigned URLs](../../../reference/aws-providers/#presigned-urls).

## See also

- [AWS Providers](../../../reference/aws-providers/): the members, their
  config and their IAM permissions.
- [Deploy an Execution-Agent Fleet](../deploy-an-execution-agent-fleet/):
  pools and their settings.
- [Agent pools](../../../explanation/service/execution-agent-fleet/#agent-pools):
  how a change of the settings gets to the agents.
