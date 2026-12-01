---
title: Run sandboxes on Kata Containers
description: Run sandboxes in Kata Containers VMs instead of gVisor by configuring the node DaemonSet for Kata and giving templates a Kata RuntimeClass with the Filesystem persistence mode.
slug: how-to/run-sandboxes-on-kata-containers
head:
  - tag: title
    content: Run sandboxes on Kata Containers · Sandbawks docs
tableOfContents: true
---

This guide shows you how to run sandboxes in [Kata Containers](https://katacontainers.io/)
virtual machines instead of gVisor, for example on an AKS node pool with Pod
Sandboxing. Kata sandboxes can pause and resume only in the `Filesystem`
persistence mode: pausing keeps the sandbox's PVCs and deletes its Pod, and
resuming starts a new VM. Memory and running processes aren't preserved.

:::caution
The Helm chart renders a single node DaemonSet, and `node.runtime` applies to all
of it. A cluster can serve either gVisor or Kata sandboxes, not both
([#10](https://github.com/hypotheosis/Sandbawks/issues/10)). This guide assumes
every node that hosts sandboxes runs Kata.
:::

## Before you begin

- Kata Containers installed on the sandbox nodes, with a RuntimeClass for it.
  Your platform may provide one; for example, AKS Pod Sandboxing provides
  `kata-vm-isolation`.
- A StorageClass that provisions volumes dynamically, for the sandboxes' PVCs.

## Find the Kata RuntimeClass and handler

List the RuntimeClasses and their CRI handlers:

```sh
kubectl get runtimeclass -o custom-columns=NAME:.metadata.name,HANDLER:.handler
```

Note the name of the Kata RuntimeClass and its handler. Check that the Kata nodes
report the same handler:

```sh
kubectl get node <kata-node> -o jsonpath='{.status.runtimeHandlers[*].name}'
```

Sandbawks treats a RuntimeClass named `kata`, or starting with `kata-`, as Kata.

## Configure the node DaemonSet for Kata

Set `node.runtime` to `kata` in your Helm values. If the Kata nodes are tainted,
add a matching toleration so the DaemonSet runs on them:

```yaml
node:
  runtime: kata
  # Only if the handler isn't `kata`, for example `kata-cc` for confidential Kata.
  # runtimeHandler: kata-cc
  tolerations:
    - key: kata
      operator: Equal
      value: "true"
      effect: NoSchedule
```

```sh
helm upgrade sandbawks oci://ghcr.io/hypotheosis/charts/sandbawks \
  --version 0.1.29 --namespace sandbawks --reuse-values -f kata-values.yaml
```

With `node.runtime: kata`, the node waits for the `kata` handler, or the
`node.runtimeHandler` you set, before it marks a node ready for sandboxes. Check
that the Kata nodes have the label:

```sh
kubectl get nodes -L sandbawks.dev/envd-staged
```

## Create a Kata template

Create a `SandboxTemplate` that uses the Kata RuntimeClass and the `Filesystem`
persistence mode:

```yaml
apiVersion: sandbawks.dev/v1alpha1
kind: SandboxTemplate
metadata:
  name: python-kata
  namespace: team-acme
spec:
  image: registry.example.com/sandboxes/python:3.12
  defaultRuntimeClass: kata-vm-isolation
  defaultTimeoutSeconds: 1800
  defaultResources:
    cpu: "1"
    memory: 1Gi
  persistenceMode: Filesystem
  securityContext:
    fsGroup: 1000
  tolerations:
    - key: kata
      operator: Equal
      value: "true"
      effect: NoSchedule
  volumeClaimTemplates:
    - metadata:
        name: workspace
        annotations:
          sandbawks.dev/mount-path: /home/user/workspace
      spec:
        storage: 10Gi
```

```sh
kubectl apply -f python-kata.yaml
```

- `defaultRuntimeClass`: the Kata RuntimeClass you found earlier.
- `persistenceMode: Filesystem`: required. Without it, or volume claim templates
  that imply it, the effective mode is `Snapshot`, which Kata doesn't support. The
  API gateway then rejects create requests with the error code
  `unsupported_persistence_mode`.
- `volumeClaimTemplates`: the data that survives a pause. Leave this out if your
  sandboxes don't need to keep files; they can still pause, but they resume empty.
- `tolerations`: needed if the Kata nodes are tainted and the RuntimeClass doesn't
  add the toleration itself.

## Create and pause a Kata sandbox

Create a sandbox from the template with your E2B SDK:

```python
from e2b import Sandbox

sbx = Sandbox.create(template="python-kata", timeout=600)
sbx.files.write("/home/user/workspace/notes.txt", "kept across pauses")
sbx.pause()

resumed = Sandbox.connect(sbx.sandbox_id)
print(resumed.files.read("/home/user/workspace/notes.txt"))
```

Check that the sandbox runs under Kata:

```sh
kubectl get sandboxes -n team-acme
```

The `Runtime` column shows the Kata RuntimeClass.

## Run a privileged container (Docker in the sandbox)

Kata is the only runtime class that accepts a privileged workload container,
because `privileged` applies inside the guest VM rather than on the node. Set
`containerSecurityContext` on the template to run a Docker daemon:

```yaml
spec:
  defaultRuntimeClass: kata-vm-isolation
  persistenceMode: Filesystem
  containerSecurityContext:
    privileged: true
```

Instead of `privileged`, you can add capabilities, for example
`capabilities.add: [SYS_ADMIN, NET_ADMIN]`. Adding capabilities outside Docker's
default set is also Kata-only. On any other runtime class the API gateway rejects
the create request with `unsupported_container_security_context`. See
[Container security context](/reference/custom-resources/sandbox/#container-security-context).

Set `privileged_without_host_devices = true` on the containerd `kata` runtime
handler, so that a privileged container doesn't get the node's host devices passed
into the guest:

```toml
[plugins."io.containerd.grpc.v1.cri".containerd.runtimes.kata]
  privileged_without_host_devices = true
```

Restart containerd after changing it.

### Put Docker's storage on a memory-backed volume

Kata shares the container's root filesystem and disk-backed `emptyDir` volumes
into the guest over virtio-fs, and overlayfs rejects a virtio-fs upper layer.
Without a fix, every `docker run` and `docker build` fails with
`failed to mount ... fstype: overlay ... err: invalid argument`. Mount
`/var/lib/docker` on a memory-backed `emptyDir`, which is a tmpfs inside the
guest:

```yaml
spec:
  defaultResources:
    cpu: "2"
    memory: 8Gi
  volumes:
    - name: docker
      mountPath: /var/lib/docker
      emptyDir:
        medium: Memory
        sizeLimit: 4Gi
```

Kata templates already use `persistenceMode: Filesystem`, which `volumes` requires (it is rejected with `Snapshot`).

The volume counts against the pod's memory limit, so `memory` here has to cover
Docker's images and layers as well as the workload. After a `Filesystem` pause
and resume the volume is empty, so Docker pulls its images again. See
[Volumes](/reference/custom-resources/sandbox/#volumes).

### Start the Docker daemon at boot

A client shouldn't have to start `dockerd` as root before its first `docker`
command. Declare it as a template service, and set the user SDK work runs as to
the image's non-root user, which must be in the `docker` group. The SDK always
sends the username `user`; when `defaultUser` names a different account, envd
runs those requests as that account (a request naming any other user, such as
`root`, still runs as that user):

```yaml
spec:
  defaultUser: user
  services:
    - name: dockerd
      user: root
      command: dockerd
      args: ["--host=unix:///var/run/docker.sock", "--group=docker"]
      ready:
        unixSocket: /var/run/docker.sock
```

envd runs as root in this setup, so it starts `dockerd` as root and runs
SDK commands as `user`. It starts the daemon before it accepts connections and
reports ready only once `/var/run/docker.sock` accepts a connection, so the
sandbox isn't handed out earlier. It restarts `dockerd` if it exits. The log is
`/var/tmp/envd/run/services/dockerd.log`. After a `Filesystem` pause and resume
envd starts `dockerd` again. See [Services](/reference/custom-resources/sandbox/#services).

## See also

- [Keep sandbox files on persistent volumes](/how-to/keep-sandbox-files-on-persistent-volumes/)
  — volume claim templates and PVC retention.
- [Run sandboxes on a dedicated node pool](/how-to/run-sandboxes-on-a-dedicated-node-pool/)
  — `node.tolerations` and template placement.
- [Helm chart reference](/reference/helm-chart/) — `node.runtime` and
  `node.runtimeHandler`.
