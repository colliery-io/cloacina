<!-- Written by helm-docs from README.md.gotmpl and values.yaml: edit those, then run `angreal helm docs`. -->
# cloacina-agent Helm chart

Deploys a fleet of [execution agents](https://colliery-io.github.io/cloacina/explanation/service/execution-agent-fleet/)
(`cloacina-agent`) — DB-less workers that register with a `cloacina-server`,
fetch compiled workflow cdylibs, execute tasks, and report results.

Agents hold **no** database connection and expose **no** HTTP surface, so they
can run outside the database trust zone. Whether work reaches the fleet is set
on the *server* via its default executor (`[server].default_executor = "fleet"`
in config.toml, or `CLOACINA_DEFAULT_EXECUTOR=fleet`); this chart just runs the
workers.

## Quick start

Each release publishes the chart to
`oci://ghcr.io/colliery-io/charts/cloacina-agent`, with the release version:

```bash
helm install fleet oci://ghcr.io/colliery-io/charts/cloacina-agent \
  --version X.Y.Z \
  --set server.url=http://my-release-cloacina-server:8080 \
  --set apiKeySecretRef.name=cloacina-agent-key
```

From a checkout of the repository:

```bash
helm install fleet charts/cloacina-agent \
  --set server.url=http://my-release-cloacina-server:8080 \
  --set apiKeySecretRef.name=cloacina-agent-key   # a Secret you manage (key: api-key)
```

For dev you can inline the key instead (renders a Secret):

```bash
helm install fleet charts/cloacina-agent \
  --set server.url=http://my-release-cloacina-server:8080 \
  --set apiKey=sk-dev-key
```

## Values

An install must set:

- `server.url`: base URL of the cloacina-server to register with;
- `apiKey` or `apiKeySecretRef.name`: an API key of role `agent`.

Each value of [`values.yaml`](./values.yaml), with its default:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| replicaCount | int | `2` | Number of agents in the fleet. Scale up for more execution capacity; the server spreads work across live agents by free capacity. |
| image.repository | string | `"ghcr.io/colliery-io/cloacina-agent"` | Agent image, published at each release. |
| image.tag | string | the chart's appVersion | Image tag. Empty: the chart's appVersion. Pin with `--set image.tag=X.Y.Z`. |
| image.pullPolicy | string | `"IfNotPresent"` | Image pull policy. |
| imagePullSecrets | list | `[]` | Image pull secrets of the pods. |
| nameOverride | string | `""` | Override of the chart name in resource names. |
| fullnameOverride | string | `""` | Override of the full resource name. |
| server.url | string | `""` | Required. Base URL of the cloacina-server to register with (REST + WS). Typically the in-cluster Service DNS of your server release, for example `http://my-release-cloacina-server:8080`. |
| server.maxConcurrency | int | `4` | Work packets each agent runs concurrently (`--max-concurrency`). |
| server.capabilities | list | `[]` | Free-form capability tags advertised at registration (`--capabilities`). |
| server.targetTripleOverride | string | `""` | Override the advertised host target triple (`--target-triple-override`). Leave empty unless you know you need it (OQ-6 fail-closed matching). |
| server.ca.configMap | string | `""` | A ConfigMap in the release namespace that holds a PEM CA file under `server.ca.key`. The chart mounts it read-only and sets `CLOACINA_AGENT_CA_FILE` (`--ca-file`); the agent trusts the CA in addition to the system roots. Set this or `server.ca.secret`, not both. |
| server.ca.secret | string | `""` | A Secret in the release namespace that holds the CA file; in place of `server.ca.configMap`. |
| server.ca.key | string | `"ca.crt"` | Key of the CA file in the ConfigMap or Secret. |
| extraCaBundle.configMap | string | `""` | A ConfigMap in the release namespace that holds a PEM bundle under `extraCaBundle.key`. The chart mounts it read-only and sets `CLOACINA_EXTRA_CA_BUNDLE` (`--extra-ca-bundle`). Set this or `extraCaBundle.secret`, not both. |
| extraCaBundle.secret | string | `""` | A Secret in the release namespace that holds the bundle; in place of `extraCaBundle.configMap`. |
| extraCaBundle.key | string | `"ca-bundle.pem"` | Key of the bundle in the ConfigMap or Secret. |
| logFormat | string | `"text"` | Format of the agent's log lines on stdout: `text` or `json` (one JSON object per line, for a log stack). In json, a line written while a task runs has the task's ids under `span` (`--log-format`). |
| apiKey | string | `""` | Inline API key of role `agent`; the chart renders a Secret. For dev: the plaintext lives in your release values. Set this or `apiKeySecretRef.name`. |
| apiKeySecretRef.name | string | `""` | Existing Secret that holds the API key of role `agent` (recommended for production). Its tenant scope decides which tenants' work the agent receives; the server refuses an agent on a key of any other role. |
| apiKeySecretRef.key | string | `"api-key"` | Key inside that Secret. |
| cache.emptyDirSizeLimit | string | `""` | Size limit of the emptyDir that holds the agent home and its artifact cache (the image's `CLOACINA_AGENT_CACHE_DIR`). Empty: no limit. |
| extraEnv | list | `[]` | Extra environment variables appended verbatim to the container. |
| resources | object | `{}` | Per-agent CPU/memory requests and limits. Empty: unset. |
| automountServiceAccountToken | bool | `false` | Mount a service account token in the pod. Off: the agent never calls the Kubernetes API, and task code runs in the agent process and could read a mounted token. Turn it on only for an identity system that needs the token in the pod. |
| podSecurityContext | object | `{"fsGroup":10001,"runAsGroup":10001,"runAsNonRoot":true,"runAsUser":10001}` | Pod-level security context. Agents run as a non-root user (uid 10001) baked into the image. |
| securityContext | object | `{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},"readOnlyRootFilesystem":true}` | Container-level security context. readOnlyRootFilesystem is on; the home and /tmp emptyDirs provide the only writable paths (cache + scratch). |
| updateStrategy | object | `{"rollingUpdate":{"maxSurge":1,"maxUnavailable":1},"type":"RollingUpdate"}` | Update strategy. RollingUpdate is safe: losing an agent mid-task triggers the server's dead-agent reclaim onto a survivor. |
| podLabels | object | `{}` | Labels of the agent pods. |
| podAnnotations | object | `{}` | Annotations of the agent pods. |
| nodeSelector | object | `{}` | Node selector of the agent pods. |
| tolerations | list | `[]` | Tolerations of the agent pods. |
| affinity | object | `{}` | Affinity of the agent pods. |

## TLS and the server's NetworkPolicy

The server listens on plain HTTP; TLS ends in the cluster, in a mesh or a
gateway in front of the server (see
[Transport Security](https://colliery-io.github.io/cloacina/how-to/service/transport-security/)).
With a gateway, set `server.url` to its `https://` address. When a private
CA signs the gateway's certificate, put the CA in a ConfigMap and name it:

```bash
kubectl create configmap cluster-ca --from-file=ca.crt=./ca.crt
helm install fleet charts/cloacina-agent \
  --set server.url=https://cloacina.internal.example.com \
  --set apiKeySecretRef.name=cloacina-agent-key \
  --set server.ca.configMap=cluster-ca
```

A CA file that cannot be read, or holds no certificate, stops the agent at
start.

The `cloacina-server` chart closes its API port to pods it does not know
(`server.networkPolicy`). Agents of this chart must be listed in the
server release's `server.networkPolicy.from`, for example by their
namespace:

```yaml
# values of the cloacina-server release
server:
  networkPolicy:
    from:
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: cloacina-agents
```

## Notes

- The image must match the **build profile** of the workflow packages it runs
  (release agents need release-built cdylibs — fidius uses bincode in release,
  JSON in debug).
- Losing an agent mid-task is safe: the server reclaims its in-flight work onto
  a surviving agent within the liveness window.
