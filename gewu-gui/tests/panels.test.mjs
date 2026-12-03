import assert from 'node:assert/strict';
import test from 'node:test';
import {dismissedKey, installProgress, latestReleases, marketplaceStatus, runtimeOptionLabel, stateKey} from '../assets/panels.mjs';

test('blocked installations never report a verified runtime', () => {
  assert.equal(marketplaceStatus({plugin:'demo', releaseId:'demo-1.0.0'}, {
    demo:{activeGeneration:'demo-1.0.0', runtime:{kind:'bundled'}, blocked:true, error:'runtime is unavailable'},
  }), 'Blocked · runtime is unavailable');
});
import * as panels from '../assets/panels.mjs';

const scope = (workspace, session) => ({workspace, session_id: session, id: 1});
const instance = (id, pluginId, uri = null) => ({id, pluginId, bindingResource: uri ? {uri} : null});

test('source installation handoff pins the release without choosing an undeclared runtime', () => {
  assert.equal(typeof panels.sourceInstallInstructions, 'function');
  const release = {plugin: 'demo', version: '1.2.3', channel: 'beta', releaseId: 'demo-1.2.3',
    package: {sha256: 'b'.repeat(64)}, provenance: {source: 'https://github.com/example/demo', sourceCommit: 'a'.repeat(40),
      buildInputs: [`installation-guide=https://example.org/blob/${'a'.repeat(40)}/INSTALL.md`, `plugin-source=https://example.org/tree/${'a'.repeat(40)}/adapter`,
        'runtime-recipe=https://user:secret@example.org/recipe', 'application-source=javascript:alert(1)']}};
  const text = panels.sourceInstallInstructions(release);
  assert.match(text, /demo 1\.2\.3 \(beta\)/);
  assert.ok(text.includes('a'.repeat(40)));
  assert.ok(text.includes('b'.repeat(64)));
  assert.match(text, /https:\/\/example.org\/blob\/[a-f0-9]{40}\/INSTALL.md/);
  assert.match(text, /https:\/\/example.org\/tree\/[a-f0-9]{40}\/adapter/);
  assert.doesNotMatch(text, /secret|javascript:|--runtime managed|--runtime bundled/);
  assert.match(text, /--resource-type/);
  assert.match(text, /gewu plugin install/);
  assert.match(panels.sourceInstallInstructions({plugin: 'legacy', version: '0.1.0', channel: 'stable'}), /not supplied/);
});

test('missing or unpinned guides do not produce executable source instructions', () => {
  const release = {plugin:'demo',version:'1.0.0',channel:'beta',provenance:{buildInputs:['installation-guide=https://example.org/blob/main/INSTALL.md']}};
  const text = panels.sourceInstallInstructions(release);
  assert.match(text, /not supplied/);
  assert.doesNotMatch(text, /gewu plugin install|blob\/main/);
});

test('source handoff includes the execution host and blocker without promising ARM support', () => {
  const release = {plugin:'demo',version:'1.0.0',channel:'beta',provenance:{buildInputs:[`installation-guide=https://example.org/blob/${'a'.repeat(40)}/INSTALL.md`]}};
  const text = panels.sourceInstallInstructions(release, {hostVersion:'0.1.7',target:{os:'linux',arch:'aarch64',libc:'glibc'},error:'No compatible runtime'});
  assert.match(text, /0\.1\.7/);
  assert.match(text, /aarch64/);
  assert.match(text, /No compatible runtime/);
  assert.match(text, /not.*guarantee|unverified/i);
});

test('normal handoff installs the selected signed release with Auto, without source prerequisites', () => {
  const text = panels.installInstructions({plugin:'gewu-browser', version:'0.1.2', channel:'beta',
    runtimePlan:{policies:['external', 'bundled']}});
  assert.match(text, /gewu plugin marketplace-install gewu-browser --version 0\.1\.2 --channel beta --runtime auto/);
  assert.match(text, /external → bundled/);
  assert.doesNotMatch(text, /SDK|staged-package|Build the application/);
  assert.match(panels.installInstructions({plugin:'demo', version:'1.0.0', channel:'stable'}), /Runtime order: bundled/);
});

test('install progress uses real download bytes inside the runtime phase', () => {
  const partial = installProgress({stage: 'runtime_download', progress: {completedBytes: 163_916_475, totalBytes: 327_832_950}});
  assert.equal(partial.indeterminate, false);
  assert.equal(partial.value, 50);
  assert.match(partial.label, /runtime/i);
  const complete = installProgress({stage: 'runtime_download', progress: {completedBytes: 327_832_950, totalBytes: 327_832_950}});
  assert.equal(complete.value, 75);
  const unknown = installProgress({stage: 'runtime_download'});
  assert.equal(unknown.indeterminate, true);
  assert.equal(installProgress({stage: 'runtime_probe'}).value, 92);
  assert.equal(installProgress({stage: 'registry_refresh'}).value, 100);
});

test('a managed runtime install names the slow micromamba/pip phase', () => {
  const state = installProgress({stage: 'runtime_acquisition'});
  assert.equal(state.indeterminate, true);
  assert.match(state.label, /micromamba \/ pip/);
});

test('installation detail shows live bytes, speed and what the installer is doing', () => {
  assert.equal(typeof panels.installDetail, 'function');
  const startedAt = 1_000_000;
  const realNow = Date.now;
  Date.now = () => startedAt + 90_000;
  try {
    const samples = [{at: startedAt + 80_000, completed: 100 * 1024 * 1024}, {at: startedAt + 90_000, completed: 300 * 1024 * 1024}];
    const detail = panels.installDetail({stage:'runtime_download',
      progress:{completedBytes:300 * 1024 * 1024, totalBytes:500 * 1024 * 1024},
      activity:'Downloading torch 61%'}, {startedAt, samples});
    assert.match(detail, /300 MB \/ 500 MB/);
    assert.match(detail, /20 MB\/s/);
    assert.match(detail, /~10s left/);
    assert.match(detail, /Downloading torch 61%/);
    assert.match(detail, /1m 30s elapsed/);
  } finally { Date.now = realNow; }
  assert.equal(panels.formatBytes(1536), '1.5 KB');
  assert.equal(panels.formatDuration(3_725_000), '1h 2m');
  assert.equal(panels.transferRate([{at:0, completed:1000}]), null);
});

test('workspace and conversation delimiters do not alias saved panel state', () => {
  assert.notEqual(dismissedKey(scope('a:b', 'c')), dismissedKey(scope('a', 'b:c')));
  assert.notEqual(dismissedKey(scope('a', 's1')), dismissedKey(scope('a', 's2')));
});

test('view state is scoped per session document so sessions keep separate selections', () => {
  const one = stateKey(scope('w', 's'), instance('i1', 'manimble', 'workspace:///one'), {id: 'editor'});
  const two = stateKey(scope('w', 's'), instance('i2', 'manimble', 'workspace:///two'), {id: 'editor'});
  assert.notEqual(one, two);
  assert.notEqual(one, stateKey(scope('w', 'other-session'), instance('i1', 'manimble', 'workspace:///one'), {id: 'editor'}));
});

test('marketplace defaults to the newest stable release for each plugin', () => {
  const releases = [
    {plugin: 'manimble', version: '0.2.0', channel: 'stable'},
    {plugin: 'manimble', version: '0.2.1', channel: 'stable'},
    {plugin: 'manimble', version: '0.3.0', channel: 'beta'},
    {plugin: 'paper', version: '0.2.0', channel: 'stable'},
    {plugin: 'paper', version: '0.10.0', channel: 'stable'},
  ];
  assert.deepEqual(latestReleases(releases).map((release) => `${release.plugin}@${release.version}`), [
    'manimble@0.2.1',
    'paper@0.10.0',
  ]);
  assert.deepEqual(latestReleases([{plugin: 'demo', version: '1.0.0', channel: 'beta'}]).map((release) => release.version), ['1.0.0']);
});

test('latest release uses SemVer precedence, including prerelease identifiers', () => {
  const versions = ['1.0.0-alpha', '1.0.0-alpha.1', '1.0.0-alpha.beta', '1.0.0-beta',
    '1.0.0-beta.2', '1.0.0-beta.11', '1.0.0-rc.1', '1.0.0', '1.0.1', '1.10.0', '2.0.0'];
  for (let i = 1; i < versions.length; i++) {
    for (const pair of [[versions[i - 1], versions[i]], [versions[i], versions[i - 1]]]) {
      assert.equal(latestReleases(pair.map(version => ({plugin: 'demo', version, channel: 'stable'})))[0].version, versions[i]);
    }
  }
});

test('marketplace metadata exposes provider choices and installation state', () => {
  assert.equal(runtimeOptionLabel({kind: 'managed', manager: 'micromamba', detail: 'micromamba detected'}), 'Managed · micromamba · micromamba detected');
  assert.equal(marketplaceStatus({plugin: 'paper', releaseId: 'paper-0.2.0', version: '0.2.0'}, {
    paper: {activeGeneration: 'paper-0.2.0', runtime: {kind: 'bundled'}},
  }), 'Installed · bundled');
  assert.equal(marketplaceStatus({plugin: 'paper', releaseId: 'paper-0.2.0', version: '0.2.0'}, {}, [
    {id: 'paper', version: '0.2.0'},
  ]), 'Installed locally · 0.2.0');
  assert.equal(marketplaceStatus({plugin: 'gewu-browser', releaseId: 'gewu-browser-0.1.1', version: '0.1.1'}, {
    'gewu-browser': {activeGeneration: 'gewu-browser-0.1.1'},
  }), 'Package installed · runtime not verified');
});

test('marketplace offers an update instead of a fresh install when a newer release exists', () => {
  const installed = {manimble: {activeGeneration: 'manimble-0.2.8', runtime: {kind: 'managed'}}};
  const releases = [
    {plugin: 'manimble', releaseId: 'manimble-0.2.8', version: '0.2.8'},
    {plugin: 'manimble', releaseId: 'manimble-0.2.9', version: '0.2.9'},
  ];
  assert.equal(marketplaceStatus(releases[1], installed, [], releases), 'Update available · 0.2.8 → 0.2.9');
  const newer = {manimble: {activeGeneration: 'manimble-0.3.0'}};
  assert.equal(marketplaceStatus(releases[1], newer, [], [...releases, {plugin: 'manimble', releaseId: 'manimble-0.3.0', version: '0.3.0'}]),
    'Newer locally · 0.3.0');
});

test('update status falls back to the installed manifest when its generation has left the index', () => {
  assert.equal(marketplaceStatus({plugin:'demo', releaseId:'demo-1.1.0', version:'1.1.0'},
    {demo:{activeGeneration:'local-build'}}, [{id:'demo',version:'1.0.0'}]), 'Update available · 1.0.0 → 1.1.0');
});
