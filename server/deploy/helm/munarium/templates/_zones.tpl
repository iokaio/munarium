{{/* SPDX-License-Identifier: Apache-2.0 */}}
{{- define "munarium.zones" -}}
{{- $zones := .Values.zones | default dict -}}
{{- $enabled := dig "enabled" false $zones -}}
{{- if not (kindIs "bool" $enabled) -}}
{{- fail "zones.enabled must be true or false" -}}
{{- end -}}
{{- if $enabled }}true{{ end -}}
{{- end -}}

{{- define "munarium.zoneRule" -}}
- maxSkew: 1
  minDomains: 2
  topologyKey: topology.kubernetes.io/zone
  whenUnsatisfiable: DoNotSchedule
  nodeTaintsPolicy: Honor
  matchLabelKeys: [pod-template-hash]
  labelSelector: { matchLabels: { app: {{ . }} } }
{{- end -}}

{{- define "munarium.zoneFloor" -}}
{{- $value := index . 1 -}}
{{- if or (not (regexMatch "^[0-9]+$" (toString $value))) (lt (int $value) 2) -}}
{{- fail (printf "zones.enabled requires %s of at least 2" (index . 0)) -}}
{{- end -}}
{{- end -}}
