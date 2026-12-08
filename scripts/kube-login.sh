#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# This job's login to the cluster, from the secret KUBE_SERVER (the k3s server's private IP) and
# the secret KUBE_TOKEN (the deploy login, allowed into namespace paperwing only).
# The cluster repo (cruxhubin/civo-cluster) sets both on this repository after every apply. The job
# runs on the runner on the network repo's jump box, which reaches the server over the private
# network. The file is in RUNNER_TEMP, which the runner empties after the job, so no login stays on
# the jump box.
set -euo pipefail
: "${KUBE_SERVER:?the secret KUBE_SERVER is not set: apply civo-cluster (with APPS_PAT)}"
: "${KUBE_TOKEN:?the secret KUBE_TOKEN is not set: apply civo-cluster (with APPS_PAT)}"

kubeconfig="$RUNNER_TEMP/kubeconfig"
umask 077
# shortcut: the server's certificate is not checked (k3s makes its CA at first boot, so nothing
# knows it in advance); the path is the private network only. Pin the CA if that ever changes.
cat > "$kubeconfig" <<KUBECONFIG
apiVersion: v1
kind: Config
clusters:
  - name: civo
    cluster:
      server: https://$KUBE_SERVER:6443
      insecure-skip-tls-verify: true
users:
  - name: deploy
    user:
      token: $KUBE_TOKEN
contexts:
  - name: civo
    context: { cluster: civo, user: deploy, namespace: paperwing }
current-context: civo
KUBECONFIG
echo "KUBECONFIG=$kubeconfig" >> "$GITHUB_ENV"
echo "Cluster login ready for $KUBE_SERVER"
