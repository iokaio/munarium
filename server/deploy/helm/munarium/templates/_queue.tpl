{{/* SPDX-License-Identifier: Apache-2.0 */}}
{{/* Every enabled worker and Server uses the same queue and reply limit. */}}
{{- define "munarium.queue" -}}
{{- if not (include "munarium.computeEnabled" .) -}}
{}
{{- else -}}
{{- $v := .Values.compute.queue | default dict -}}
{{- if hasKey $v "enabled" -}}
{{- fail "Remove compute.queue.enabled. Use compute.enabled to switch Code Mode on or off." -}}
{{- end -}}
{{- $q := dict -}}
{{- range $key, $default := dict "environment" "local" "name" "default" -}}
  {{- $id := dig $key $default $v -}}
  {{- if or (not (kindIs "string" $id)) (empty $id) (ne (trim $id) $id) (gt (len $id) 1024) (regexMatch "\\p{Cc}" $id) (contains "$(" $id) -}}
    {{- fail (printf "compute.queue.%s must be a literal trimmed name of 1 to 1024 UTF-8 bytes without control characters" $key) -}}
  {{- end -}}
  {{- $_ := set $q $key $id -}}
{{- end -}}
{{- $revision := toString (dig "policyRevision" "1" $v) -}}
{{- if or (not (regexMatch "^[1-9][0-9]{0,18}$" $revision)) (and (eq (len $revision) 19) (gt $revision "9223372036854775807")) -}}
  {{- fail "compute.queue.policyRevision must be an integer from 1 through 9223372036854775807 (quote large values)" -}}
{{- end -}}
{{- $_ := set $q "policyRevision" $revision -}}
{{- $numbers := dict "connections" 16 "length" 0 "tenant" 0 "tokenRuns" 0 "waitMs" 30000 "callDeadlineSecs" 300
    "standardMillicores" 500 "largeMillicores" 1000 "excludeTickets" 8 "excludeMs" 3000 -}}
{{- if ne $v.parallelism nil -}}
  {{- $_ := set $numbers "parallelism" 1 -}}
{{- end -}}
{{- range $key, $default := $numbers -}}
  {{- $raw := toString (dig $key $default $v) -}}
  {{- if or (not (regexMatch "^(0|[1-9][0-9]{0,9})$" $raw)) (gt (int64 $raw) 2147483647) (and (eq $raw "0") (ne $key "length") (ne $key "tenant") (ne $key "tokenRuns")) -}}
    {{- fail (printf "invalid compute.queue.%s integer" $key) -}}
  {{- end -}}
  {{- $_ := set $q $key (int64 $raw) -}}
{{- end -}}
{{- if or (and $q.tenant (lt $q.tenant $q.tokenRuns)) (and $q.length (lt $q.length (max $q.tenant $q.tokenRuns))) -}}
  {{- fail "compute.queue needs tokenRuns <= tenant <= length after resolution" -}}
{{- end -}}
{{- if or (gt $q.callDeadlineSecs 3600) (gt (add $q.waitMs 47000) (mul $q.callDeadlineSecs 1000)) -}}
  {{- fail "compute.queue.callDeadlineSecs must cover waitMs plus 47 seconds and be at most 3600" -}}
{{- end -}}
{{- $_ := set $q "grace" (add 55 (div (add $q.waitMs 999) 1000)) -}}
{{- if or (lt $q.standardMillicores 500) (lt $q.largeMillicores (max 1000 $q.standardMillicores)) -}}
  {{- fail "compute.queue requires standardMillicores >= 500 and largeMillicores >= 1000 and >= standardMillicores" -}}
{{- end -}}
{{/* Match the serving Deployment. An empty strategy in queue mode
adds one pod. Builders never open worker connections. */}}
{{- $serving := include "munarium.maxReplicas" . | int -}}
{{- $surge := 1 -}}
{{- if .Values.strategy -}}
  {{- $surge = include "munarium.surge" (list $serving .Values.strategy) | int -}}
{{- end -}}
{{- $_ := set $q "connections" (max $q.connections (mul 2 (add $serving $surge))) -}}
{{- if gt (add 32 (mul 18 $q.connections)) 4294967295 -}}
  {{- fail "compute.queue.connections would exceed the Membership length field" -}}
{{- end -}}
{{- mustToJson $q -}}
{{- end -}}
{{- end -}}

{{/* Match the worker's parent allowance. Check the reply allocation by
division so a large connection count cannot overflow the product. */}}
{{- define "munarium.queueResources" -}}
{{- $q := include "munarium.queue" . | fromJson -}}
{{- $resources := .Values.compute.resources | default (dict "limits" (dict "cpu" "2" "memory" "1Gi")) -}}
{{- $limits := $resources.limits | default dict -}}
{{- if or (empty $limits.cpu) (empty $limits.memory) -}}
  {{- fail "compute.queue needs finite CPU and memory limits" -}}
{{- end -}}
{{- $large := include "munarium.computeLarge" . -}}
{{- $disk := ternary 536870912 67108864 (ne $large "") -}}
{{- if and (empty .Values.sourceStore.account) (empty (.Values.sourceStore.s3 | default dict).bucket) (lt (include "munarium.downloadDiskBytes" . | int64) (int64 $disk)) -}}
  {{- fail (printf "PostgreSQL originals need downloadDiskBytes of at least %d for this queue" $disk) -}}
{{- end -}}
{{- $cpu := include "munarium.milliCpu" $limits.cpu | int64 -}}
{{- $need := add 250 (ternary $q.largeMillicores $q.standardMillicores (ne $large "")) -}}
{{- if lt $cpu $need -}}
  {{- fail (printf "compute.queue needs a CPU limit of at least %dm" $need) -}}
{{- end -}}
{{- $mib := include "munarium.memoryMi" $limits.memory | int64 -}}
{{- $extra := max 0 (sub $q.connections 16) -}}
{{- $available := sub $mib (add 256 (mul 2 $extra) (ternary 1344 320 (ne $large ""))) -}}
{{- $growth := max 0 (sub (add 32 (mul 18 $q.connections)) 4096) -}}
{{- if or (lt $available 0) (gt (mul 128 $growth) (div (mul $available 1048576) $q.connections)) -}}
  {{- fail "compute.queue needs more worker memory for the profile and connections" -}}
{{- end -}}
{{- end -}}

{{/* Validate the switch even when the worker itself is disabled. */}}
{{- define "munarium.scaleWorkers" -}}
{{- $a := (.Values.compute | default dict).autoscaling | default dict -}}
{{- $v := toString (dig "enabled" false $a) -}}
{{- if eq $v "true" -}}
true
{{- else if ne $v "false" -}}
{{- fail "compute.autoscaling.enabled must be true or false" -}}
{{- end -}}
{{- end -}}
