{{/* SPDX-License-Identifier: Apache-2.0 */}}
{{/*
The MUNARIUM_REPLICA_COUNT value: the most Server processes that may share the
database, without the extra pods of an update. Every Server group renders it.

providerReplicaCount omitted, null, "" or "auto": the serving replicas, or the
most that the autoscaler may start, plus the builder replicas when that group
is enabled (SCALE-2) and the search Servers. A serving pod that also builds
(through an override) is one process and counts once. The count is at least 1.
A positive integer: that fixed number, even when it differs from replicas.
Anything else fails the render rather than starting pods that refuse to boot.
*/}}
{{- define "munarium.providerReplicaCount" -}}
{{- $v := "auto" -}}
{{- if and (not (kindIs "invalid" .Values.providerReplicaCount)) (ne (toString .Values.providerReplicaCount) "") -}}
{{- $v = toString .Values.providerReplicaCount -}}
{{- end -}}
{{- if and (include "munarium.autoscaling" .) (eq $v "1") -}}
{{- fail "autoscaling cannot be used with providerReplicaCount=1, the count of a single Server process such as platform-v1" -}}
{{- end -}}
{{- if eq $v "auto" -}}
{{- $builders := 0 -}}
{{- if include "munarium.builderEnabled" . -}}
{{- $builders = include "munarium.builderReplicas" . | int -}}
{{- end -}}
{{- if include "munarium.searchEnabled" . -}}
{{- $builders = add $builders (include "munarium.searchCount" . | int) | int -}}
{{- end -}}
{{- max 1 (add (include "munarium.maxReplicas" . | int) $builders) -}}
{{- else if regexMatch "^[1-9][0-9]*$" $v -}}
{{- $v -}}
{{- else -}}
{{- fail (printf "providerReplicaCount must be omitted, \"auto\" or a positive integer; got %s" $v) -}}
{{- end -}}
{{- end -}}

{{/* "true" when the serving pods have an autoscaler (1.7.0), else "". */}}
{{- define "munarium.autoscaling" -}}
{{- if (.Values.autoscaling | default dict).enabled -}}
true
{{- end -}}
{{- end -}}

{{/* The most serving pods outside an update. */}}
{{- define "munarium.maxReplicas" -}}
{{- if include "munarium.autoscaling" . -}}
{{- int (dig "maxReplicas" 6 .Values.autoscaling) -}}
{{- else -}}
{{- int .Values.replicas -}}
{{- end -}}
{{- end -}}

{{/*
How many pods an update adds to a group of `replicas`. Takes a list of the
number and the strategy. Kubernetes uses 25% and rounds a percentage up.
*/}}
{{- define "munarium.surge" -}}
{{- $strategy := index . 1 | default dict -}}
{{- if eq (dig "type" "" $strategy) "Recreate" -}}
0
{{- else -}}
{{- $surge := toString (dig "rollingUpdate" "maxSurge" "25%" $strategy) -}}
{{- if hasSuffix "%" $surge -}}
{{- div (add (mul (index . 0 | int) (trimSuffix "%" $surge | int)) 99) 100 -}}
{{- else -}}
{{- int $surge -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/*
"true" when the optional builder group is enabled (SCALE-2), else "".
Values carried from a v1.4 release (`--reuse-values`) have no `builder` key,
which reads as disabled; so does `builder: null`.
*/}}
{{- define "munarium.builderEnabled" -}}
{{- $b := .Values.builder -}}
{{- if and (kindIs "map" $b) (eq (toString (index $b "enabled")) "true") -}}
true
{{- end -}}
{{- end -}}

{{/* Reused v1.4 values have no defaults for a newly enabled builder group. */}}
{{- define "munarium.builderReplicas" -}}
{{- $replicas := dig "replicas" 1 .Values.builder -}}
{{- if not (regexMatch "^[0-9]+$" (toString $replicas)) -}}
{{- fail (printf "builder.replicas must be a non-negative integer; got %v" $replicas) -}}
{{- end -}}
{{- int $replicas -}}
{{- end -}}

{{/*
"true" when the optional compute worker is enabled (1.7.0), else "". Values
carried from an earlier release (`--reuse-values`) have no `compute` key,
which reads as disabled.
*/}}
{{- define "munarium.computeEnabled" -}}
{{- $c := .Values.compute -}}
{{- if and (kindIs "map" $c) (eq (toString (index $c "enabled")) "true") -}}
true
{{- end -}}
{{- end -}}

{{/*
"true" when the operator allows large tables, else "". One value sets the
worker and the serving pods, so the two cannot differ.
*/}}
{{- define "munarium.computeLarge" -}}
{{- $v := toString (dig "large" false .Values.compute) -}}
{{- if eq $v "true" -}}
true
{{- else if ne $v "false" -}}
{{- fail (printf "compute.large must be true or false; got %q" $v) -}}
{{- end -}}
{{- end -}}

{{/*
MUNARIUM_DOWNLOAD_DISK_BYTES of each Server pod. Reused values from an earlier
release have no key, so the default of values.yaml is repeated here. A number
from a values file arrives as a float.
*/}}
{{- define "munarium.downloadDiskBytes" -}}
{{- $v := .Values.downloadDiskBytes -}}
{{- if kindIs "invalid" $v -}}
{{- $v = 17179869184 -}}
{{- end -}}
{{- $n := toString $v -}}
{{- if kindIs "float64" $v -}}
{{- $n = eq $v (floor $v) | ternary (printf "%.0f" $v) $n -}}
{{- end -}}
{{- if not (regexMatch "^[1-9][0-9]{0,14}$" $n) -}}
{{- fail (printf "downloadDiskBytes must be a positive whole number of bytes, such as 17179869184 for 16 GiB; got %v" $v) -}}
{{- end -}}
{{- $n -}}
{{- end -}}

{{/*
MUNARIUM_SHUTDOWN_DELAY_SECS of the serving and search pods, with the default of
values.yaml repeated for reused values, as above.
*/}}
{{- define "munarium.shutdownDelaySecs" -}}
{{- $v := .Values.shutdownDelaySecs -}}
{{- if kindIs "invalid" $v -}}
{{- $v = 10 -}}
{{- end -}}
{{- $n := toString $v -}}
{{- if kindIs "float64" $v -}}
{{- $n = eq $v (floor $v) | ternary (printf "%.0f" $v) $n -}}
{{- end -}}
{{- if not (regexMatch "^(0|[1-9][0-9]{0,14})$" $n) -}}
{{- fail (printf "shutdownDelaySecs must be a whole number of seconds, 0 or more; got %v" $v) -}}
{{- end -}}
{{- $n -}}
{{- end -}}

{{/* A Kubernetes amount of storage in bytes: 64Gi, 1.5T or 8589934592. */}}
{{- define "munarium.storageBytes" -}}
{{- $v := toString . -}}
{{- $unit := regexFind "[KMGTP]i$|[kMGTP]$" $v -}}
{{- $n := trimSuffix $unit $v -}}
{{- if not (regexMatch "^[0-9]+([.][0-9]+)?([eE][+]?[0-9]+)?$" $n) -}}
{{- fail (printf "builder.staging.sizeLimit: cannot read the amount %q; write it like 64Gi" $v) -}}
{{- end -}}
{{- $scale := dict "" 1 "k" 1e3 "M" 1e6 "G" 1e9 "T" 1e12 "P" 1e15 "Ki" 1024 "Mi" 1048576 "Gi" 1073741824 "Ti" 1099511627776 "Pi" 1125899906842624 -}}
{{- printf "%.0f" (mulf (float64 $n) (index $scale $unit)) -}}
{{- end -}}

{{/*
Server's temporary files go to /tmp (TMPDIR is unset), and the root filesystem
is read-only. Every Server pod mounts this volume.
*/}}
{{- define "munarium.scratchMount" -}}
- { name: scratch, mountPath: /tmp }
{{- end -}}

{{/*
Its limit is 1 GiB above the budget. Only the budget limits uploads and
downloads: their files have no name, and Kubernetes normally counts only files
that have one, such as an unpacked text index. A cluster that measures with
project quotas may count all. Takes the root context and the space that builds
need there in addition, or nil.
*/}}
{{- define "munarium.scratchVolume" -}}
{{- $bytes := add (include "munarium.downloadDiskBytes" (index . 0) | int64) 1073741824 -}}
{{- with index . 1 -}}
{{- $bytes = add $bytes (include "munarium.storageBytes" . | int64) -}}
{{- end -}}
# For uploads, downloads and builds. Disk-backed, lost with the pod.
- name: scratch
  emptyDir: { sizeLimit: {{ $bytes | quote }} }
{{- end -}}

{{/* A processor amount in thousandths: 1, "1.5" or "1500m". */}}
{{- define "munarium.milliCpu" -}}
{{- $v := toString . -}}
{{- if regexMatch "^[0-9]+m$" $v -}}
{{- trimSuffix "m" $v -}}
{{- else if regexMatch "^[0-9]+([.][0-9]{1,3})?$" $v -}}
{{- round (mulf (float64 $v) 1000) 0 | int -}}
{{- else -}}
{{- fail (printf "compute.resources: cannot read the processor amount %q; write it like 1, 1.5 or 1500m" $v) -}}
{{- end -}}
{{- end -}}

{{/* A memory amount in MiB: "1024Mi" or "1Gi". */}}
{{- define "munarium.memoryMi" -}}
{{- $v := toString . -}}
{{- if regexMatch "^[0-9]+Mi$" $v -}}
{{- trimSuffix "Mi" $v -}}
{{- else if regexMatch "^[0-9]+Gi$" $v -}}
{{- mul 1024 (trimSuffix "Gi" $v | int) -}}
{{- else -}}
{{- fail (printf "compute.resources: cannot read the memory amount %q; write it in Mi or Gi" $v) -}}
{{- end -}}
{{- end -}}

{{/*
The compute worker's resources, checked. Reused values from an earlier release
have none, so the defaults of values.yaml are repeated here.
*/}}
{{- define "munarium.computeResources" -}}
{{- $r := .Values.compute.resources | default (dict "requests" (dict "cpu" "1" "memory" "1Gi") "limits" (dict "cpu" "2" "memory" "1Gi")) -}}
{{- $requests := $r.requests | default dict -}}
{{- $limits := $r.limits | default dict -}}
{{- $request := $requests.cpu | default $limits.cpu -}}
{{- if or (not $request) (lt (include "munarium.milliCpu" $request | int) 1000) -}}
{{- fail (printf "compute.resources.requests.cpu (%v) must be at least 1: leave headroom for the worker and its runs" ($request | default "none")) -}}
{{- end -}}
{{- if and $limits.cpu (lt (include "munarium.milliCpu" $limits.cpu | int) 1000) -}}
{{- fail (printf "compute.resources.limits.cpu (%v) must be at least 1" $limits.cpu) -}}
{{- end -}}
{{- $memory := 0 -}}
{{- if $limits.memory -}}
{{- $memory = include "munarium.memoryMi" $limits.memory | int -}}
{{- end -}}
{{- if lt $memory 768 -}}
{{- fail (printf "compute.resources.limits.memory (%v) must be at least 768Mi: allow for the parent, a standard reservation and headroom" ($limits.memory | default "none")) -}}
{{- end -}}
{{- toYaml $r -}}
{{- end -}}

{{/*
"true" when Server's listeners serve TLS (1.6.0), else "". TLS is the
default: values without a `tls` key, as carried by `--reuse-values` from a
1.5 release, render TLS, and so does `tls.enabled` unset. Only an explicit
`tls.enabled: false` renders the plaintext opt-out.
*/}}
{{- define "munarium.tlsEnabled" -}}
{{- $t := .Values.tls -}}
{{- if not (and (kindIs "map" $t) (eq (toString (index $t "enabled")) "false")) -}}
true
{{- end -}}
{{- end -}}

{{/*
"true" when the gateway's listener serves HTTPS (1.6.0), else "". The same
rule as Server's listener: absent values (a 1.5 release's `--reuse-values`)
and `gateway.tls.enabled` unset render HTTPS; only an explicit
`gateway.tls.enabled: false` renders the HTTP listener on 80.
*/}}
{{- define "munarium.gatewayTlsEnabled" -}}
{{- $t := (.Values.gateway | default dict).tls -}}
{{- if not (and (kindIs "map" $t) (eq (toString (index $t "enabled")) "false")) -}}
true
{{- end -}}
{{- end -}}

{{/* The Secret holding the gateway listener's certificate and key. */}}
{{- define "munarium.gatewayTlsSecretName" -}}
{{- dig "tls" "secretName" "munarium-gateway-tls" ((.Values.gateway | default dict)) -}}
{{- end -}}

{{/*
One time limit of the gateway: dict "key" "value" "default". An absent value
(`--reuse-values` from an older release) takes the default. The form is the
Gateway API's duration, checked here because the API server would only refuse
it in the middle of an upgrade.
*/}}
{{- define "munarium.gatewayDuration" -}}
{{- $v := ternary .default (toString .value) (kindIs "invalid" .value) -}}
{{- if not (regexMatch "^([0-9]{1,5}(h|m|s|ms)){1,4}$" $v) -}}
{{- fail (printf "gateway.%s: %q is not a duration such as 3600s, 1h30m or 0s (no limit)" .key $v) -}}
{{- end -}}
{{- $v -}}
{{- end -}}

{{/* How long a pod may start. Until then no other probe stops it, for example
while it updates the database. Values from before 1.7.0 have no such key. */}}
{{- define "munarium.startupProbe" -}}
{{- $probe := .Values.startupProbe | default dict -}}
periodSeconds: {{ $probe.periodSeconds | default 5 | int64 }}
failureThreshold: {{ $probe.failureThreshold | default 120 | int64 }}
{{- end -}}

{{/* The Secret holding Server's certificate and key. */}}
{{- define "munarium.tlsSecretName" -}}
{{- dig "secretName" "munarium-server-tls" (.Values.tls | default dict) -}}
{{- end -}}

{{/* The two parts that a search Server has in common with the others. */}}
{{- define "munarium.databaseEnv" -}}
{{- $pooler := .Values.database | default dict -}}
{{- with $pooler.poolerSecretName -}}
- name: MUNARIUM_DATABASE_URL
  valueFrom:
    secretKeyRef: { name: {{ . | quote }}, key: {{ $pooler.poolerSecretKey | default "uri" | quote }} }
# PostgreSQL itself, for migrations.
- name: MUNARIUM_DATABASE_DIRECT_URL
{{- else -}}
- name: MUNARIUM_DATABASE_URL
{{- end }}
  valueFrom:
    secretKeyRef: { name: munarium-cell-a-app, key: uri } # CNPG-generated app secret
{{- end -}}

{{- define "munarium.sourceEnv" -}}
# The most Server processes that may share the database.
- { name: MUNARIUM_REPLICA_COUNT, value: {{ include "munarium.providerReplicaCount" . | quote }} }
{{- /* Values carried from an earlier release have no `s3` key. */}}
{{- $s3 := .Values.sourceStore.s3 | default dict }}
{{- if and .Values.sourceStore.account $s3.bucket }}
{{- fail "set sourceStore.account or sourceStore.s3.bucket, not both: one store keeps the documents" }}
{{- end }}
{{- if .Values.sourceStore.account }}
- { name: MUNARIUM_SOURCE_STORE, value: az }
- { name: MUNARIUM_AZURE_STORAGE_ACCOUNT, value: {{ .Values.sourceStore.account | quote }} }
- { name: MUNARIUM_AZURE_BLOB_CONTAINER, value: {{ .Values.sourceStore.container | quote }} }
- { name: MUNARIUM_BLOB_AUTH, value: managed_identity }
- { name: MUNARIUM_AZURE_CLIENT_ID, value: {{ .Values.workloadIdentity.clientId | quote }} }
{{- else if $s3.bucket }}
{{- if not (or $s3.region $s3.endpoint) }}
{{- fail "sourceStore.s3.region is required with sourceStore.s3.bucket, unless sourceStore.s3.endpoint is set" }}
{{- end }}
- { name: MUNARIUM_SOURCE_STORE, value: s3 }
- { name: MUNARIUM_S3_BUCKET, value: {{ $s3.bucket | quote }} }
{{- with $s3.region }}
- { name: MUNARIUM_S3_REGION, value: {{ . | quote }} }
{{- end }}
{{- with $s3.endpoint }}
- { name: MUNARIUM_S3_ENDPOINT, value: {{ . | quote }} }
{{- end }}
{{- with $s3.secretName }}
- name: MUNARIUM_S3_ACCESS_KEY_ID
  valueFrom:
    secretKeyRef: { name: {{ . | quote }}, key: access-key-id }
# The name of the variable that holds the secret key, not the key.
- { name: MUNARIUM_S3_SECRET_KEY_REF, value: S3_SECRET_ACCESS_KEY }
- name: S3_SECRET_ACCESS_KEY
  valueFrom:
    secretKeyRef: { name: {{ . | quote }}, key: secret-access-key }
{{- end }}
{{- else }}
# No blob account configured: keep document bytes in Postgres so a
# plain `helm install` works with no Azure.
- { name: MUNARIUM_SOURCE_STORE, value: pg }
{{- end }}
{{- if include "munarium.searchEnabled" . }}
{{- if not (or .Values.sourceStore.account $s3.bucket) }}
{{- fail "searchServers.enabled needs sourceStore.account or sourceStore.s3.bucket: the indexes stay in the same store" }}
{{- end }}
- { name: MUNARIUM_RETRIEVAL_MODE, value: datastore }
- { name: MUNARIUM_DATASTORE_ARTIFACT_STORE, value: {{ ternary "az" "s3" (not (empty .Values.sourceStore.account)) }} }
- { name: MUNARIUM_DATASTORE_ARTIFACT_CONTAINER, value: {{ required "searchServers.artifactStore is required with searchServers.enabled: the container or bucket that keeps the indexes" .Values.searchServers.artifactStore | quote }} }
{{- end }}
{{- end -}}

{{/*
The environment every Server group shares: store, database, auth, logging, the
budget for temporary files, the provider replica count, source store, Matrix
and document intelligence. The serving Deployment appends its sign-in and
compute settings, the builder group its role settings.
*/}}
{{- define "munarium.serverEnv" -}}
- { name: MUNARIUM_STORE, value: postgres }
{{- with (include "munarium.queue" . | fromJson) }}
- { name: MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID, value: {{ .environment | quote }} }
{{- end }}
{{ include "munarium.databaseEnv" . }}
- { name: MUNARIUM_AUTH_MODE, value: static }
- { name: MUNARIUM_STATIC_TOKENS, value: {{ .Values.staticTokens | quote }} }
- { name: MUNARIUM_LOG, value: info }
- { name: MUNARIUM_DOWNLOAD_DISK_BYTES, value: {{ include "munarium.downloadDiskBytes" . | quote }} }
{{- $sessions := (.Values.console | default dict).sessions | default "legacy" }}
{{- if eq $sessions "enabled" }}
- { name: MUNARIUM_CONSOLE_SESSIONS, value: enabled }
{{- else if ne $sessions "legacy" }}
{{- fail "console.sessions must be legacy or enabled" }}
{{- end }}
{{- if include "munarium.tlsEnabled" . }}
- { name: MUNARIUM_TLS_CERT_FILE, value: /etc/munarium/tls/tls.crt }
- { name: MUNARIUM_TLS_KEY_FILE, value: /etc/munarium/tls/tls.key }
{{- else }}
# The explicit plaintext opt-out (tls.enabled: false).
- { name: MUNARIUM_TLS, value: disabled }
{{- end }}
{{- with (.Values.tls | default dict).publicUrl }}
{{- if and (include "munarium.tlsEnabled" $) (hasPrefix "http://" (lower .)) }}
{{- fail (printf "tls.publicUrl %q is an http:// origin but Server serves TLS (tls.enabled): browsers would be sent to plain HTTP. Use the https:// origin, or set tls.enabled: false (the explicit plaintext opt-out)" .) }}
{{- end }}
- { name: MUNARIUM_CONSOLE_PUBLIC_URL, value: {{ . | quote }} }
{{- end }}
{{- if ne (.Values.mcp | default dict).setPolicy nil }}
- { name: MUNARIUM_MCP_SET_POLICY, value: /etc/munarium/mcp-sets/policy.json }
{{- end }}
{{- if (.Values.mcp | default dict).generationPolicy }}
- { name: MUNARIUM_MCP_GENERATION_POLICY, value: /etc/munarium/mcp-generation/policy.json }
{{- end }}
{{ include "munarium.sourceEnv" . }}
{{- if .Values.matrix.baseUrl }}
- { name: MUNARIUM_MATRIX_BASE_URL, value: {{ .Values.matrix.baseUrl | quote }} }
{{- end }}
{{- if .Values.matrix.adminUrl }}
- { name: MUNARIUM_MATRIX_ADMIN_URL, value: {{ .Values.matrix.adminUrl | quote }} }
{{- end }}
{{- if .Values.docIntel.provider }}
- { name: MUNARIUM_DOCINTEL, value: {{ .Values.docIntel.provider | quote }} }
- { name: MUNARIUM_DOCINTEL_ENDPOINT, value: {{ .Values.docIntel.endpoint | quote }} }
- { name: MUNARIUM_DOCINTEL_AUTH, value: managed_identity }
{{- end }}
{{- end -}}

{{/*
"true" when separate Servers hold the search indexes (1.7.0), else "". Values
carried from an earlier release have no `searchServers` key.
*/}}
{{- define "munarium.searchEnabled" -}}
{{- $s := .Values.searchServers -}}
{{- if and (kindIs "map" $s) (eq (toString (index $s "enabled")) "true") -}}
true
{{- end -}}
{{- end -}}

{{- define "munarium.searchReplicas" -}}
{{- $replicas := dig "replicas" 2 .Values.searchServers -}}
{{- if not (regexMatch "^[1-9][0-9]*$" (toString $replicas)) -}}
{{- fail (printf "searchServers.replicas must be a positive integer; got %v" $replicas) -}}
{{- end -}}
{{- int $replicas -}}
{{- end -}}

{{/* One list of groups as JSON: its name and its members with their replicas.
Empty without one. Takes a list of the context and the key. */}}
{{- define "munarium.searchGroupList" -}}
{{- $root := index . 0 -}}
{{- $key := index . 1 -}}
{{- $list := index $root.Values.searchServers $key | default dict -}}
{{- $members := list -}}
{{- $seen := dict -}}
{{- range $list.members | default list -}}
{{- $at := printf "searchServers.%s.members" $key -}}
{{- $name := toString (.name | default "") -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]{0,28}[a-z0-9])?$" $name) -}}
{{- fail (printf "%s needs a name of at most 30 lower-case letters, digits and '-' for each group; got %q" $at $name) -}}
{{- end -}}
{{- if hasKey $seen $name -}}
{{- fail (printf "%s has %s twice" $at $name) -}}
{{- end -}}
{{- $_ := set $seen $name true -}}
{{- $replicas := .replicas -}}
{{- if kindIs "invalid" $replicas -}}
{{- $replicas = include "munarium.searchReplicas" $root -}}
{{- end -}}
{{- if not (regexMatch "^[1-9][0-9]*$" (toString $replicas)) -}}
{{- fail (printf "%s: replicas of %s must be a positive integer; got %v" $at $name $replicas) -}}
{{- end -}}
{{- $members = append $members (dict "name" $name "replicas" (int $replicas)) -}}
{{- end -}}
{{- if and $list.name (not $members) -}}
{{- fail (printf "searchServers.%s.members is required with a name: at least one group" $key) -}}
{{- end -}}
{{- if $members -}}
{{- $name := toString ($list.name | default "") -}}
{{- if not (regexMatch "^[A-Za-z0-9._-]+$" $name) -}}
{{- fail (printf "searchServers.%s.name is required with members: letters, digits, '-', '_' and '.', and a new one for each change" $key) -}}
{{- end -}}
{{- toJson (dict "name" $name "members" $members) -}}
{{- end -}}
{{- end -}}

{{/* What one release runs, as JSON. `groups` has each group of both lists once,
with the larger number of replicas. `whole` says whether Servers that hold all
indexes run. */}}
{{- define "munarium.searchPlan" -}}
{{- $s := .Values.searchServers -}}
{{- $now := include "munarium.searchGroupList" (list . "groups") -}}
{{- $before := include "munarium.searchGroupList" (list . "groupsBefore") -}}
{{- $all := eq (toString (dig "all" false ($s.groupsBefore | default dict))) "true" -}}
{{- if and (or $before $all) (not $now) -}}
{{- fail "searchServers.groupsBefore needs searchServers.groups: to return to one group, name a list with a single member" -}}
{{- end -}}
{{- if and $before $all -}}
{{- fail "searchServers.groupsBefore has all and members: set the one that the release runs now" -}}
{{- end -}}
{{- $lists := list -}}
{{- range list $now $before -}}
{{- if . -}}
{{- $lists = append $lists (fromJson .) -}}
{{- end -}}
{{- end -}}
{{- if and $before (eq (first $lists).name (last $lists).name) -}}
{{- fail (printf "searchServers.groups and searchServers.groupsBefore both have the name %s: give a changed list a new one" (first $lists).name) -}}
{{- end -}}
{{- $replicas := dict -}}
{{- range $lists -}}
{{- range .members -}}
{{- $_ := set $replicas .name (max (int .replicas) (int (get $replicas .name | default 0))) -}}
{{- end -}}
{{- end -}}
{{- $groups := list -}}
{{- range $name := keys $replicas | sortAlpha -}}
{{- $groups = append $groups (dict "name" $name "replicas" (get $replicas $name)) -}}
{{- end -}}
{{- toJson (dict "lists" $lists "groups" $groups "whole" (or $all (not $now))) -}}
{{- end -}}

{{/* All search Servers of the release together. */}}
{{- define "munarium.searchCount" -}}
{{- $plan := include "munarium.searchPlan" . | fromJson -}}
{{- $count := 0 -}}
{{- if $plan.whole -}}
{{- $count = include "munarium.searchReplicas" . | int -}}
{{- end -}}
{{- range $plan.groups -}}
{{- $count = add $count (int .replicas) | int -}}
{{- end -}}
{{- $count -}}
{{- end -}}

{{/* The lists of groups for both kinds of Servers. Takes the plan. */}}
{{- define "munarium.searchGroupsEnv" -}}
{{- range $at, $list := .lists -}}
{{- $groups := list -}}
{{- range .members -}}
{{- $group := .name -}}
{{- $origins := list -}}
{{- range until (int .replicas) -}}
{{- $origins = append $origins (printf "https://munarium-search-%s-%d.munarium-search-group:50053" $group .) -}}
{{- end -}}
{{- $groups = append $groups (printf "%s=%s" $group (join ", " $origins)) -}}
{{- end }}
- name: {{ eq $at 0 | ternary "MUNARIUM_SEARCH_GROUPS" "MUNARIUM_SEARCH_GROUPS_BEFORE" }}
  value: {{ printf "%s: %s" .name (join "; " $groups) | quote }}
{{- end -}}
{{- end -}}

{{/* A Server that answers requests and leaves the indexes to the others. */}}
{{- define "munarium.searchClientEnv" -}}
{{- if include "munarium.searchEnabled" . -}}
{{- $plan := include "munarium.searchPlan" . | fromJson -}}
{{- $origins := list -}}
{{- range until (include "munarium.searchReplicas" . | int) -}}
{{- $origins = append $origins (printf "https://munarium-search-%d.munarium-search:50053" .) -}}
{{- end -}}
# Other Servers hold the search indexes, over mutual TLS.
- { name: MUNARIUM_SERVER_ROLE, value: serving }
{{- if $plan.whole }}
- { name: MUNARIUM_SEARCH_SERVERS, value: {{ join "," $origins | quote }} }
{{- end }}
{{- include "munarium.searchGroupsEnv" $plan }}
- { name: MUNARIUM_SEARCH_CA_FILE, value: /etc/munarium/search/ca.crt }
- { name: MUNARIUM_SEARCH_CERT_FILE, value: /etc/munarium/search/tls.crt }
- { name: MUNARIUM_SEARCH_KEY_FILE, value: /etc/munarium/search/tls.key }
{{- end -}}
{{- end -}}

{{/* Takes a list of the context and the name of the Secret. */}}
{{- define "munarium.searchTlsVolume" -}}
- name: search-tls
  secret:
    secretName: {{ index . 1 | quote }}
    defaultMode: 0440
{{- end -}}

{{- define "munarium.searchClientSecret" -}}
{{- dig "tls" "clientSecretName" "munarium-search-client-tls" .Values.searchServers -}}
{{- end -}}

{{- define "munarium.mcpPolicyMount" -}}
- { name: mcp-generation-policy, mountPath: /etc/munarium/mcp-generation, readOnly: true }
{{- end -}}

{{- define "munarium.tlsMount" -}}
- { name: tls, mountPath: /etc/munarium/tls, readOnly: true }
{{- end -}}

{{/* Owner and group read only; the pod's fsGroup gives the group. */}}
{{- define "munarium.tlsVolume" -}}
- name: tls
  secret:
    secretName: {{ include "munarium.tlsSecretName" . | quote }}
    defaultMode: 0440
{{- end -}}

{{/* The probe scheme follows the REST listener. */}}
{{- define "munarium.probeScheme" -}}
{{- if include "munarium.tlsEnabled" . }}, scheme: HTTPS{{ end -}}
{{- end -}}

{{- define "munarium.mcpPolicyVolume" -}}
- name: mcp-generation-policy
  configMap:
    name: munarium-mcp-generation-policy
{{- end -}}
