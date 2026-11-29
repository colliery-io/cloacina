---
title: "Transport Security"
description: "What is encrypted in transit inside a Kubernetes install, what a service mesh or a gateway must do, the chart's network policies, and the agent's --ca-file"
sidebar:
  order: 59
---

`cloacina-server` listens on plain HTTP only. It has no Transport Layer
Security (TLS) listener and accepts no certificate. A component in the
cluster must end the TLS connections of the clients, the agents and the
server. This component is a service mesh with mutual TLS (mTLS), or a gateway
or an ingress in front of the server. Without one of them, API keys and task
data go in clear text inside the cluster.

## What is encrypted in transit

| Connection | Protocol | Encrypted by |
|---|---|---|
| Browser, `cloacinactl`, SDKs → server, from outside the cluster | HTTP, WebSocket | the ingress or gateway (`ingress.tls` of the chart), from the client to the ingress |
| Agent → server: register, heartbeat, results, package downloads, the delivery WebSocket | HTTP, WebSocket | a mesh, or a gateway that the agents call with `https://` and `wss://` |
| Server → server: a reactor inject that goes to the replica that owns the reactor (`reactorAffinity.enabled`) | HTTP to the pod IP | a mesh only: the call goes to a pod IP, not through a gateway |
| Server, compiler → PostgreSQL | PostgreSQL | the settings of the database URL; the bundled PostgreSQL of the chart has no TLS configuration |
| Server → identity provider, Kubernetes API | HTTPS | the TLS client of the server |
| Server → alert webhook | HTTP or HTTPS, as its URL says | the TLS client of the server, for an `https://` URL |

Each authenticated request has an API key in its `Authorization` header.
Agent keys, the keys of a sign-in and the bootstrap key all go through these
connections.

## With a service mesh

The mesh must:

- give mTLS to the server pods, the agent pods in the tenant namespaces
  (`cloacina-tenant-<tenant>`) and the compiler pods.
- include the traffic between server pods to a pod IP, for the reactor
  forwarding above.
- keep 8080 as the API port that the agents call. The agent NetworkPolicy
  allows egress to the server pods on that port only.

The server makes the tenant namespaces and the agent pods itself. If the mesh
injects by namespace label, put the label on each tenant namespace. The
server keeps the labels that it did not write. If the mesh injects by pod
annotation or pod label, set them on the agent pool (`pod_annotations`,
`pod_labels` of the pool settings).

## With a gateway

The agents connect to the server through the gateway. Set
`fleet.agentServerUrl` to the `https://` address of the gateway, for example
`https://cloacina.internal.example.com`. The agent then uses `https://` and
`wss://` with that URL. The gateway must:

- send HTTP requests and WebSocket upgrades to the server Service on port
  8080.
- be a peer in `server.networkPolicy.from`. If it is not, the NetworkPolicy of
  the server refuses it.

A gateway does not include the forwarding from server to server. With
`reactorAffinity.enabled` and more than one replica, that call stays plain
HTTP between the server pods.

### A private CA: `--ca-file`

The agent trusts the system root certificates of its image. If a private
certificate authority (CA) signs the certificate of the gateway, give the CA
to the agent:

- `--ca-file <path>`, or `CLOACINA_AGENT_CA_FILE`: a PEM file with one or more
  CA certificates. The HTTP client and the WebSocket connector of the agent
  trust them, and also the system roots.
- The agent does not start if it cannot read the file, if the file is not
  PEM, or if the file has no certificate. The error gives the path.
- The `cloacina-agent` chart mounts the file from a ConfigMap or a Secret:
  `server.ca.configMap` or `server.ca.secret`, with the key in
  `server.ca.key` (default `ca.crt`).

## The chart's network policies

By default, the `cloacina-server` chart closes its ports. The policies need a
Container Network Interface (CNI) plugin that enforces NetworkPolicy. On a
CNI that does not enforce it, they have no effect. Traffic from the node of a pod
always gets in, whatever the policy. Thus the kubelet probes pass, and
`kubectl port-forward` continues to work.

| Port | Open to by default | Value to open it | Value to turn it off |
|---|---|---|---|
| Server API, 8080 | the server pods; with `fleet.actuator=kubernetes`, the pods labelled `cloacina.managed=true` in namespaces labelled `cloacina.managed=true` (the agents) | `server.networkPolicy.from` | `server.networkPolicy.enabled=false` |
| Server metrics, 9090 (`metrics.port`, with `metrics.enabled`) | nobody | `metrics.networkPolicy.from` | `metrics.networkPolicy.enabled=false` |
| Chart compiler, 9000 (`/health`, `/v1/status`) | nobody | `compiler.networkPolicy.from` | `server.networkPolicy.enabled=false` |
| Bundled PostgreSQL, 5432 | the server pods and the compiler of the chart; with `fleet.actuator=kubernetes` and `fleet.compiler.enabled`, the tenant compilers | `postgresql.networkPolicy.from` | `postgresql.networkPolicy.enabled=false` |

Each `from` is a list of NetworkPolicy peers. Put these peers in
`server.networkPolicy.from`:

- the ingress controller or the gateway. The UI and `cloacinactl` from outside
  the cluster come through it.
- the agents that you operate yourself (`fleet.externalAgents=true`, the
  `cloacina-agent` chart).
- the tools in the cluster that call the API.

```yaml
server:
  networkPolicy:
    from:
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: ingress-nginx
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: cloacina-agents
```

The policies control ingress only. The chart does not limit the egress of the
server pods (to the database, the identity provider, webhooks and the
Kubernetes API). The agent pods and the tenant compiler pods have their own
egress policies, which the server writes. See
[Deploying to Kubernetes](../deploying-to-kubernetes/#hardened-agent-pods--networkpolicy).

### Bundled PostgreSQL password

If `postgresql.auth.password` is empty (the default), the chart makes a
32-character password at install. It keeps the password in the Secret
`<release>-postgresql`, key `POSTGRES_PASSWORD`. Each `helm upgrade` reads it
again from that Secret. The server and the compiler get it from the Secret,
so it is not in their manifests.

If you set a password, the chart uses that value. The value goes into a URL,
so use only letters and digits. PostgreSQL reads the password only at its
first start. To change it later, run `ALTER ROLE` in the database, and set the
same value in `postgresql.auth.password`.

`helm template` and `helm install --dry-run` cannot read the Secret of a
release. Thus they show a new value.

## The agent NetworkPolicy and the server's start

With `fleet.actuator=kubernetes` and `fleet.networkPolicy.enabled` (the
default), the server writes a NetworkPolicy in each tenant namespace. At
start, the server checks that it can do this. If it cannot, it does not start.
It needs these items:

- The variables `CLOACINA_SERVER_NAMESPACE` and
  `CLOACINA_SERVER_POD_SELECTOR`. The chart sets them.
- The permission for its ServiceAccount to `create`, `patch` and `delete`
  `networkpolicies` (`networking.k8s.io`) in all namespaces. The ClusterRole
  of the chart gives this permission. The server checks with a
  `SelfSubjectAccessReview`. All authenticated identities can create one,
  with the Kubernetes default role `system:basic-user`.

The log line gives the missing variables or verbs. To run without the agent
policy, set `fleet.networkPolicy.enabled=false`.

## Upgrading

See the upgrade note in the
[cloacina-server chart README](https://github.com/colliery-io/cloacina/tree/main/charts/cloacina-server#upgrade-note-the-api-port-and-bundled-postgres-are-closed).
Before the upgrade, do one of these steps:

- Put the ingress controller or gateway, the agents that you operate
  yourself, and the tools in the cluster in `server.networkPolicy.from`. Put
  the other clients of the bundled PostgreSQL in
  `postgresql.networkPolicy.from`.
- Set `server.networkPolicy.enabled=false` and
  `postgresql.networkPolicy.enabled=false` to keep the ports open.
