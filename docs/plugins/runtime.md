# Packed runtime ABI

A runtime archive contains:

```text
runtime.json
bin/launch
bin/probe
<engine payload>
```

`runtime.json` uses `schemaVersion: "gewu.runtime/v1"` and declares the plugin,
semantic version, target OS/architecture/libc, launcher, `launcherMode`, probe,
capabilities and required `installation` object. GeWu selects a compatible
target/profile and verifies the manifest bytes against signed metadata.

`installation.kind` is explicit and strictly validated:

- `ready`: the archive is ready to probe without environment preparation;
- `pixi-pack`: requires contained `archive` and `unpacker` paths and
  `environmentName: "env"`; preparation runs offline at the final digest-owned
  prefix before probing. The unpacker and payload ship inside the archive.

`launcherMode` is independent of acquisition and preparation:

- `adapter`: the launcher starts the adapter itself; GeWu invokes it directly;
- `interpreter`: GeWu probes and starts the package's backend entry with the
  runtime environment. Synthesized external/managed wrappers use this mode.

All bundled runtimes are prepared and probed at their final private prefix,
not a temporary directory that will later move. Preparation receipts detect
relocation. `probeTimeoutSeconds`, when supplied, is bounded to 1–300 seconds.

The adapter receives only these host-owned variables:

```text
GEWU_PLUGIN_ROOT
GEWU_RUNTIME_ROOT
GEWU_WORKSPACE_ROOT
GEWU_RUNTIME_TARGET
```

Application settings describe user choices such as a dataset or document; they
do not contain development-machine executable paths in marketplace releases.
Local source packages may bind an explicit interpreter in a host-local launcher;
that is a development deployment, not a second runtime protocol.
