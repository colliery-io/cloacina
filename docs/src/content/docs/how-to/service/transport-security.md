---
title: "Transport Security"
description: "What is encrypted in transit inside a Kubernetes install, what a service mesh or a gateway must do, the chart's network policies, and the agent's --ca-file"
sidebar:
  order: 59
---

`cloacina-server` listens on plain HTTP only, with no Transport Layer Security
(TLS). A service mesh with mutual TLS (mTLS), or a gateway or an ingress in
front of the server, must end the TLS connections. Without one of them, API
keys and task data go in clear text inside the cluster.

## What is encrypted in transit

| Connection | Protocol | Encrypted by |
|---|---|---|
| Browser, `cloacinactl`, SDKs → server, from outside the cluster | HTTP, WebSocket | the ingress or gateway (`ingress.tls` of the chart), from the client to the ingress |
| Agent → server: register, heartbeat, results, package downloads, the delivery WebSocket | HTTP, WebSocket | a mesh, or a gateway that the agents call with `https://` and `wss://` |
| Server → server: a reactor inject that goes to the replica that owns the reactor (`reactorAffinity.enabled`) | HTTP to the pod IP | a mesh only: the call goes to a pod IP, not through a gateway |
| Server, compiler → PostgreSQL | PostgreSQL | the settings of the database URL; the bundled PostgreSQL of the chart has no TLS configuration |
| Server → identity provider, Kubernetes API | HTTPS | the TLS client of the server |
| Server → alert webhook | HTTP or HTTPS, as its URL says | the TLS client of the server, for an `https://` URL |

## With a service mesh

The mesh must:

- give mTLS to the server pods, the agent pods in the tenant namespaces
  (`cloacina-tenant-<tenant>`) and the compiler pods.
- include the traffic between server pods to a pod IP, for the reactor
  forwarding above.
- keep 8080 as the API port that the agents call. The agent NetworkPolicy
  allows egress to the server pods on that port only.

The server makes the tenant namespaces and the agent pods itself. If the mesh
injects by namespace label, put the label on each tenant namespace: the
server keeps the labels that it did not write. If the mesh injects by pod
annotation or label, set `pod_annotations` or `pod_labels` on the agent pool.

## With a gateway

The agents connect to the server through the gateway. Set
`fleet.agentServerUrl` to the `https://` address of the gateway, for example
`https://cloacina.internal.example.com`. The agent then uses `https://` and
`wss://` with that URL. The gateway must:

- send HTTP requests and WebSocket upgrades to the server Service on port
  8080.
- be a peer in `server.networkPolicy.from`. If it is not, the NetworkPolicy of
  the server refuses it.

With `reactorAffinity.enabled` and more than one replica, the forwarding from
server to server stays plain HTTP: it does not go through the gateway.

### A private CA: `--ca-file`

The agent trusts the system root certificates of its image. If a private
certificate authority (CA) signs the certificate of the gateway, give the CA
to the agent:

- `--ca-file <path>` (`CLOACINA_AGENT_CA_FILE`): a PEM file with one or more
  CA certificates. The agent trusts them and the system roots.
- The agent does not start if it cannot read the file, or if the file has no
  PEM certificate.
- The `cloacina-agent` chart mounts the file from `server.ca.configMap` or
  `server.ca.secret`, with the key in `server.ca.key` (default `ca.crt`).

## The chart's network policies

By default, the `cloacina-server` chart closes its ports. The policies need a
Container Network Interface (CNI) plugin that enforces NetworkPolicy. Traffic
from the node of a pod always gets in, so the kubelet probes and
`kubectl port-forward` work.

| Port | Open to by default | Value to open it | Value to turn it off |
|---|---|---|---|
| Server API, 8080 | the server pods; with `fleet.actuator=kubernetes`, the pods labelled `cloacina.managed=true` in namespaces labelled `cloacina.managed=true` (the agents) | `server.networkPolicy.from` | `server.networkPolicy.enabled=false` |
| Server metrics, 9090 (`metrics.port`, with `metrics.enabled`) | nobody | `metrics.networkPolicy.from` | `metrics.networkPolicy.enabled=false` |
| Chart compiler, 9000 (`/health`, `/v1/status`) | nobody | `compiler.networkPolicy.from` | `server.networkPolicy.enabled=false` |
| Bundled PostgreSQL, 5432 | the server pods and the compiler of the chart; with `fleet.actuator=kubernetes` and `fleet.compiler.enabled`, the tenant compilers | `postgresql.networkPolicy.from` | `postgresql.networkPolicy.enabled=false` |

Each `from` is a list of NetworkPolicy peers. Put the ingress controller or
the gateway, the agents that you operate yourself and the tools in the
cluster in `server.networkPolicy.from`. See
[Network policies](../deploying-to-kubernetes/#network-policies) for an
example.

The policies control ingress only. The chart does not limit the egress of the
server pods (to the database, the identity provider, webhooks and the
Kubernetes API). The agent pods and the tenant compiler pods have their own
egress policies, which the server writes. See
[Deploying to Kubernetes](../deploying-to-kubernetes/#hardened-agent-pods--networkpolicy).

### Bundled PostgreSQL password

With an empty `postgresql.auth.password`, the chart keeps a generated
password in the Secret `<release>-postgresql` (see
[Deploying to Kubernetes](../deploying-to-kubernetes/#bundled-postgresql-demonstration-or-development)).
If you set a password, use only letters and digits, because the value goes
into a URL. PostgreSQL reads the password only at its first start. To change
it later, run `ALTER ROLE` in the database, and set the same value in the
chart. `helm template` and `helm install --dry-run` cannot read the Secret,
so they show a new value.

## The agent NetworkPolicy and the server's start

With `fleet.actuator=kubernetes` and `fleet.networkPolicy.enabled` (the
default), the server writes a NetworkPolicy in each tenant namespace. The
server does not start if it cannot.

It needs `CLOACINA_SERVER_NAMESPACE` and
`CLOACINA_SERVER_POD_SELECTOR`, which the chart sets. It also needs the permission to
`create`, `patch` and `delete` `networkpolicies` in all namespaces (the
ClusterRole of the chart). It checks the permission with a
`SelfSubjectAccessReview`. The log line gives what is missing. To run without
the agent policy, set `fleet.networkPolicy.enabled=false`.

## Upgrading

For the upgrade to closed network policies, see the upgrade notes in the
[changelog](https://github.com/colliery-io/cloacina/blob/main/CHANGELOG.md).
