# Plugin compatibility and acceptance

- Public adapter API: `gewu.plugin/v1`, see [protocol and fixtures](protocol-v1.md).
- The first public distribution protocol is uniformly v1: release, marketplace,
  runtime-plan and runtime. Installation differences use typed providers and
  explicit installation/launcher modes, not alternate schema versions. Only the
  formal v1 structures in [release format](release-format.md) are accepted;
  development catalogs and installed runtimes may need regeneration/reinstallation.
- Browser-native applications use `views[].kind: "webapp"` (see [authoring](authoring.md)). Local GUI uses isolated `gui.gewu.localhost` / per-view `apps.gewu.localhost` origins by default. Remote deployments configure `--public-origin` and `--plugin-app-origin-template`; without usable origins the agent tools still work but opening the view returns `APP_ORIGIN_NOT_CONFIGURED`.
- Verified development platform: Linux. On macOS independent process-group registration is not implemented; only use adapters that can end and reap their workers on their own. No Windows lifecycle support is claimed.
- The reference package is `gewu-server/tests/fixtures/plugin-adapter`. It exercises an opaque iframe, a native service through the separate GUI proxy, file results, progress, cancellation and real shutdown. Browser refresh can restore layouts and attach to current server activity. Restarting the server does not resume native work.
- Run the explicit [Host verification commands](../../README.md#verify) for host regressions. Use Marketplace's application gate with a real release test manifest when application packages and their native runtime dependencies are ready. Fixture results are not a substitute for those smoke tests.

## Real application gate

`python3 "$GEWU_MARKETPLACE_ROOT/deploy/check-plugin-applications.py" /path/to/applications.json --gewu-root "$GEWU_ROOT"` requires
a nonempty manifest with unique plugin IDs. Use `--require-plugins id1,id2` to
enforce the exact expected application set. Each entry supplies `id`,
`package`, `settings`, `workspace`, `scenario`, `guiSpec` and `realSmokeArgv`
(an argv array, not shell text). Paths are absolute or relative to the manifest.
Use disposable workspaces and configure native dependencies explicitly.

The gate runs the native smoke, stdio conformance scenario and each application's
registered browser tests against the actual GeWu server/GUI. Set `GEWU_BIN` if
the binary is not `target/debug/gewu`. An application browser spec must scope
Open actions to its plugin row because the bundled Marketplace is also listed.

The default browser suite does not register application tests without both
`GEWU_APP_SPEC` and `GEWU_APP_PLUGIN`; its success alone certifies only the
fixture host. Record package versions/hashes and passed, failed or blocked native
and GUI checks when reporting application compatibility.
