# GeWu release formats

The first public plugin protocol has one version: `gewu.plugin/v1`,
`gewu.release/v1`, `gewu.marketplace/v1`, `gewu.runtime-plan/v1` and
`gewu.runtime/v1`. These identify different objects in the same protocol,
not alternate installation implementations. Development formats are not
accepted; this is not a migration or backwards-compatibility layer.

Each release contains:

- a stable `releaseId`, plugin/version/channel, and GeWu compatibility range;
- a small package artifact with URL, byte count, and lowercase SHA-256;
- one required `runtimePlan` containing signed provider preference `policies`
  and target-specific `providers`;
- capabilities, permissions, release notes, and source/build provenance.

The host never activates a package solely because it appears in an index. It
downloads the package and selected runtime, verifies both digests, rejects
unsafe archive paths, validates `plugin.json` and `runtime.json`, runs the
runtime probe, and only then atomically commits `plugins/state.json`. The active
pointer is derived from committed state; failures retain the previous generation.

Release descriptors used by the shared packer are kept in each application
repository as `plugins/gewu/release.json`.

## Runtime plan

`providers[].kind` selects the acquisition strategy, not a schema version:

- `external`: executable hints and bounded probe arguments for an existing runtime;
- `managed`: a supported manager, package list and probe for a host-owned prefix;
- `bundled`: immutable archive/manifest references, `profile` (`core`, `pdf` or
  `tex`), `requirements`, `unpackedBytes` and `installedBytesUpperBound`.

There is no parallel top-level `runtimes` array or implicit bundled fallback.
List every fallback explicitly in the plan's provider order. Bundle requirements
contain `minimumGlibc` on Linux or `minimumOsVersion` on macOS. The installed
budget must cover the unpacked size; duplicate bundle target/profile pairs are
rejected. `runtimeSchema` is unnecessary: every manifest uses runtime v1.
Optional `requiredFeatures` names capabilities (`offline-pixi-pack`,
`webapp-origin`), never historical protocol versions. Software versions and
the release's `gewu.host` compatibility range remain independent of protocol v1.

The canonical schema is `gewu-protocol/schema/release.v1.schema.json`.
Marketplace and standalone runtime-plan schemas reference it by
`urn:gewu:release:v1`; validators must register that local schema instead of
fetching a remote definition.

## Publication

Build the package with Marketplace's `publisher/plugin_release.py`. Pack a prepared runtime with
Python 3.11+ and the existing `jsonschema` dependency:

```sh
python3 "$GEWU_MARKETPLACE_ROOT/publisher/plugin_runtime.py" \
  --schema-root "$GEWU_ROOT/gewu-protocol/schema" \
  --root /path/to/runtime --out /path/to/new-output \
  --profile core --minimum-system-version 2.28
```

The minimum is the tested glibc or macOS version, not the build machine's default.
For pixi-pack also supply `--installed-bytes-upper-bound` covering the prepared
environment. The packer validates formal runtime v1 before writing and emits
archive/manifest hashes, byte counts, profile, requirements and disk budget.
The publisher supplies immutable URLs for those bytes in a bundled provider.

Generate a formal marketplace v1 index from formal release v1 records, then sign
the exact index bytes with Ed25519. Publish an immutable snapshot at
`catalog/snapshots/<sha256>/index.json` with its detached `.sig`, and atomically
update `catalog/current.v1.json` to `{"sha256":"<sha256>"}`. Direct repositories
may serve `index.v1.json` and its `.sig` instead. The Host checks signatures,
digests, repository identity and timestamp rollback for both transports.

Changing a manifest changes its archive and release hashes; rebuild and re-sign
rather than editing published metadata in place. Deploy the matching Host and
catalog together. Old development installations may need a backed-up reinstall;
the Host does not silently rewrite existing generations.
