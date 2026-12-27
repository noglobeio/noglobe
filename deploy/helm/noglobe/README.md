# noglobe Helm chart

One noglobe server on Kubernetes. A cluster of several nodes on Kubernetes is not
supported yet.

```sh
kubectl create namespace noglobe
kubectl -n noglobe create secret generic noglobe-root \
  --from-literal=password='AT-LEAST-12-CHARACTERS'
helm install noglobe ./deploy/helm/noglobe -n noglobe
```

The service speaks plain HTTP; put an ingress or gateway with TLS in front for
access from outside the cluster.

## Values

| Key | Default | Meaning |
|---|---|---|
| `image.repository` | `noglobe/noglobe` | Image |
| `image.tag` | chart `appVersion` | Version to run |
| `rootPasswordSecret` | `noglobe-root` | Existing secret with the root password under `password` |
| `service.type` / `service.port` | `ClusterIP` / `9000` | S3 and console service |
| `persistence.data.size` / `.storageClass` | `100Gi` / cluster default | Object storage volume (local or block, not NFS) |
| `persistence.config.size` / `.storageClass` | `1Gi` / cluster default | Configuration and master key |
| `resources` | 500m / 1Gi req, 4Gi limit | Container resources |

Back up the master key (in the config volume); without it, encrypted data cannot
be read.
