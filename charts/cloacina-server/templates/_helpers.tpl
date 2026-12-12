{{/*
Expand the name of the chart.
*/}}
{{- define "cloacina-server.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Fully qualified resource name.
*/}}
{{- define "cloacina-server.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{/*
Chart label.
*/}}
{{- define "cloacina-server.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Common labels — applied to every resource.
*/}}
{{- define "cloacina-server.labels" -}}
helm.sh/chart: {{ include "cloacina-server.chart" . }}
{{ include "cloacina-server.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{/*
Selector labels — the server Deployment's own `selector`, which cannot change
on upgrade. The chart's compiler pods carry them too: to select the server
pods, use serverSelectorLabels.
*/}}
{{- define "cloacina-server.selectorLabels" -}}
app.kubernetes.io/name: {{ include "cloacina-server.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/*
The labels of the server pods only (CLOACINA-T-1285): the selector labels and
the server component. The PDB, the Services and the pod anti-affinity select
on them.
*/}}
{{- define "cloacina-server.serverSelectorLabels" -}}
{{ include "cloacina-server.selectorLabels" . }}
app.kubernetes.io/component: server
{{- end -}}

{{/*
serverSelectorLabels as a `key=value,key=value` CSV — the form the K8s actuator
parses from CLOACINA_SERVER_POD_SELECTOR to build the agent NetworkPolicy egress
rule (CLOACI-T-0819). MUST stay in lockstep with serverSelectorLabels above.
*/}}
{{- define "cloacina-server.selectorLabelsCSV" -}}
app.kubernetes.io/name={{ include "cloacina-server.name" . }},app.kubernetes.io/instance={{ .Release.Name }},app.kubernetes.io/component=server
{{- end -}}

{{/*
Image reference. Defaults image.tag to .Chart.AppVersion when unset.
*/}}
{{- define "cloacina-server.image" -}}
{{- $tag := default .Chart.AppVersion .Values.image.tag -}}
{{- printf "%s:%s" .Values.image.repository $tag -}}
{{- end -}}

{{/*
Compiler image reference (CLOACI-I-0105). Defaults the repository to the
server repo with `-compiler` swapped in, and the tag to .Chart.AppVersion.
*/}}
{{- define "cloacina-server.compilerImage" -}}
{{- $repo := .Values.compiler.image.repository | default (.Values.image.repository | replace "cloacina-server" "cloacina-compiler") -}}
{{- $tag := default .Chart.AppVersion .Values.compiler.image.tag -}}
{{- printf "%s:%s" $repo $tag -}}
{{- end -}}

{{/*
Image of the per-tenant compilers (CLOACINA-T-1034). Defaults to the image of
the chart's own compiler.
*/}}
{{- define "cloacina-server.tenantCompilerImage" -}}
{{- $repo := .Values.fleet.compiler.image.repository | default .Values.compiler.image.repository | default (.Values.image.repository | replace "cloacina-server" "cloacina-compiler") -}}
{{- $tag := .Values.fleet.compiler.image.tag | default .Values.compiler.image.tag | default .Chart.AppVersion -}}
{{- printf "%s:%v" $repo $tag -}}
{{- end -}}

{{/*
Whether the chart renders its own compiler for public: "true" or "". Not with
the fleet compilers on: the server then runs public's compiler like every
tenant's, with public's build role (CLOACINA-T-1063).
*/}}
{{- define "cloacina-server.chartCompiler" -}}
{{- $fleetCompilers := and (eq .Values.fleet.actuator "kubernetes") .Values.fleet.compiler.enabled -}}
{{- if and .Values.compiler.enabled (not $fleetCompilers) -}}true{{- end -}}
{{- end -}}

{{/*
Fleet-actuator ServiceAccount name. Defaults to "<fullname>-fleet".
*/}}
{{- define "cloacina-server.fleetServiceAccountName" -}}
{{- if .Values.fleet.serviceAccount.name -}}
{{- .Values.fleet.serviceAccount.name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-fleet" (include "cloacina-server.fullname" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{/*
Validate the database wiring. Fails the install with a clear message if
neither path is configured.
*/}}
{{- define "cloacina-server.validateDatabase" -}}
{{- $hasUrl := and .Values.database.url (ne .Values.database.url "") -}}
{{- $hasSecret := and .Values.databaseUrlSecretRef.name (ne .Values.databaseUrlSecretRef.name "") -}}
{{- $hasBundled := .Values.postgresql.enabled -}}
{{- if not (or $hasUrl $hasSecret $hasBundled) -}}
{{- fail "cloacina-server: configure exactly one of `database.url`, `databaseUrlSecretRef.name`, or `postgresql.enabled=true`" -}}
{{- end -}}
{{- end -}}

{{/*
Validate where tenant code runs (CLOACINA-T-1075). The server runs no tenant
code in its process unless `server.singleTrust` is true: every task goes to
the agent fleet. An install must say where the agents come from, or choose
single trust.
*/}}
{{- define "cloacina-server.validateFleet" -}}
{{- $actuator := eq .Values.fleet.actuator "kubernetes" -}}
{{- $external := .Values.fleet.externalAgents -}}
{{- $singleTrust := .Values.server.singleTrust -}}
{{- if not (or $actuator $external $singleTrust) -}}
{{- fail "cloacina-server: the server runs tenant tasks only on agents. Set `fleet.actuator=kubernetes` (the server makes the agents), or `fleet.externalAgents=true` (you run agents, for example with the cloacina-agent chart), or `server.singleTrust=true` (every tenant is trusted as much as the server, and tenant code runs in the server process)" -}}
{{- end -}}
{{- if and .Values.extraCaBundle.configMap .Values.extraCaBundle.secret -}}
{{- fail "cloacina-server: set one of `extraCaBundle.configMap` or `extraCaBundle.secret`, not both" -}}
{{- end -}}
{{- /* CLOACINA-T-1411: the build cache sccache. */ -}}
{{- if eq .Values.fleet.compiler.cache.kind "sccache" -}}
{{- if not $singleTrust -}}
{{- fail "cloacina-server: `fleet.compiler.cache.kind=sccache` needs `server.singleTrust=true`. All tenants use one object storage key, and the build code of a tenant can read that key and write cache entries under the prefix of another tenant" -}}
{{- end -}}
{{- if not .Values.fleet.compiler.cache.sccache.bucket -}}
{{- fail "cloacina-server: `fleet.compiler.cache.kind=sccache` needs `fleet.compiler.cache.sccache.bucket`" -}}
{{- end -}}
{{- if not .Values.fleet.compiler.cache.sccache.existingSecret -}}
{{- fail "cloacina-server: `fleet.compiler.cache.kind=sccache` needs `fleet.compiler.cache.sccache.existingSecret`, the Secret with the object storage keys" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
The extra CA bundle of WASM plugins' wasi:http (CLOACINA-T-1398): the
variable, the mount and the volume of the server and compiler containers.
Each renders nothing when neither `extraCaBundle.configMap` nor
`extraCaBundle.secret` is set.
*/}}
{{- define "cloacina-server.extraCaBundleEnv" -}}
{{- if or .Values.extraCaBundle.configMap .Values.extraCaBundle.secret }}
- name: CLOACINA_EXTRA_CA_BUNDLE
  value: {{ printf "/etc/cloacina/extra-ca/%s" .Values.extraCaBundle.key | quote }}
{{- end }}
{{- end -}}

{{- define "cloacina-server.extraCaBundleMount" -}}
{{- if or .Values.extraCaBundle.configMap .Values.extraCaBundle.secret }}
- name: extra-ca
  mountPath: /etc/cloacina/extra-ca
  readOnly: true
{{- end }}
{{- end -}}

{{- define "cloacina-server.extraCaBundleVolume" -}}
{{- if .Values.extraCaBundle.configMap }}
- name: extra-ca
  configMap:
    name: {{ .Values.extraCaBundle.configMap }}
    items:
      - key: {{ .Values.extraCaBundle.key }}
        path: {{ .Values.extraCaBundle.key }}
{{- else if .Values.extraCaBundle.secret }}
- name: extra-ca
  secret:
    secretName: {{ .Values.extraCaBundle.secret }}
    items:
      - key: {{ .Values.extraCaBundle.key }}
        path: {{ .Values.extraCaBundle.key }}
{{- end }}
{{- end -}}

{{/*
The tenants file (CLOACINA-T-1517). `tenantsFileOn` is "true" when the server
reads a tenants file: from `tenants.existingConfigMap`, or from the chart's
ConfigMap when `tenants.items` is not empty or `tenants.allowEmpty` is true.
`tenantsConfigMapRendered` is "true" when the chart renders its own ConfigMap.
Each is empty otherwise.
*/}}
{{- define "cloacina-server.tenantsConfigMapRendered" -}}
{{- if and (not .Values.tenants.existingConfigMap) (or .Values.tenants.items .Values.tenants.allowEmpty) -}}
true
{{- end -}}
{{- end -}}

{{- define "cloacina-server.tenantsFileOn" -}}
{{- if or .Values.tenants.existingConfigMap (include "cloacina-server.tenantsConfigMapRendered" .) -}}
true
{{- end -}}
{{- end -}}

{{- define "cloacina-server.tenantsConfigMapName" -}}
{{- .Values.tenants.existingConfigMap | default (printf "%s-tenants" .Release.Name) -}}
{{- end -}}

{{- define "cloacina-server.tenantsFileKey" -}}
{{- if .Values.tenants.existingConfigMap -}}
{{- .Values.tenants.existingConfigMapKey -}}
{{- else -}}
tenants.yaml
{{- end -}}
{{- end -}}
