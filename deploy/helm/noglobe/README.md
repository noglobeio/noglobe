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

## Ingress

Off by default. With an ingress controller in the cluster and a certificate in the
secret `noglobe-tls`:

```yaml
# ingress.yaml, for helm install … -f ingress.yaml
ingress:
  enabled: true
  className: nginx
  host: s3.example.com
  annotations:
    nginx.ingress.kubernetes.io/proxy-body-size: "0"
    nginx.ingress.kubernetes.io/proxy-request-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-read-timeout: "300"
  tls:
    - secretName: noglobe-tls
      hosts: [s3.example.com]
```

Whatever the controller is:

- **Lift its limit for the size of a request.** ingress-nginx refuses more than 1 MiB
  otherwise, and uploads fail with status 413. The annotations above are for ingress-nginx;
  other controllers have their own.
- **It must pass on the `Host` header and the path unchanged.** Clients sign both, and a
  change ends in `SignatureDoesNotMatch`. Most controllers do that by default.
- **Turn off buffering of requests**, or every upload is written to a disk of the controller
  first.

## Values

| Key | Default | Meaning |
|---|---|---|
| `image.repository` | `noglobe/noglobe` | Image |
| `image.tag` | chart `appVersion` | Version to run |
| `rootPasswordSecret` | `noglobe-root` | Existing secret with the root password under `password` |
| `service.type` / `service.port` | `ClusterIP` / `9000` | S3 and console service |
| `ingress.enabled` | `false` | Make an Ingress |
| `ingress.className` | cluster default | Ingress class |
| `ingress.host` | none | Name of the server, needed when enabled |
| `ingress.annotations` / `ingress.tls` | none | Passed on as they are |
| `persistence.data.size` / `.storageClass` | `100Gi` / cluster default | Object storage volume (local or block, not NFS) |
| `persistence.config.size` / `.storageClass` | `1Gi` / cluster default | Configuration and master key |
| `resources` | 500m / 1Gi req, 4Gi limit | Container resources |

Back up the master key (in the config volume); without it, encrypted data cannot
be read.
