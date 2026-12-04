{{- define "artcraft-cloud.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}{{ .Release.Name | trunc 63 | trimSuffix "-" }}{{- else -}}{{ printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" }}{{- end -}}
{{- end -}}

{{- define "artcraft-cloud.labels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end -}}

{{- define "artcraft-cloud.selector" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "artcraft-cloud.secretName" -}}
{{- if .Values.admin.existingSecret -}}{{ .Values.admin.existingSecret }}{{- else -}}{{ include "artcraft-cloud.fullname" . }}{{- end -}}
{{- end -}}

{{- define "artcraft-cloud.s3SecretName" -}}
{{- if .Values.storage.s3.existingSecret -}}{{ .Values.storage.s3.existingSecret }}{{- else -}}{{ printf "%s-s3" (include "artcraft-cloud.fullname" .) }}{{- end -}}
{{- end -}}
