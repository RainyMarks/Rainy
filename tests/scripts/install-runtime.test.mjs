/** The Linux runtime installer: a downloaded base (the IDE tools) and a shipped application layer (the Rust Host), reuse of
 *  an unchanged base across versions, pruning, and the SSH modes. Linux only (flock, symlinks). */
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import test from 'node:test'

const script = fileURLToPath(new URL('../../scripts/install-runtime.py', import.meta.url))
const linux = process.platform === 'linux'
const digestOf = bytes => createHash('sha256').update(bytes).digest('hex')

function workspace(t) {
  const home = mkdtempSync(join(tmpdir(), 'rainy-runtime-home-'))
  t.after(() => rmSync(home, { recursive: true, force: true }))
  return { home, owned: join(home, '.rainy-agent/runtime') }
}

const python = (home, args, input) => JSON.parse(execFileSync('python3', [script, ...args], { env: { ...process.env, HOME: home }, input, encoding: 'utf8' }))
/** The installer's own content identity of a directory. */
const contentOf = directory => execFileSync('python3', ['-B', '-c', `import importlib.util,sys
spec = importlib.util.spec_from_file_location('r', sys.argv[1]); m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
print(m.content_digest(sys.argv[2]))`, script, directory], { encoding: 'utf8' }).trim()

/** A runtime tree as stage-linux.py stages it, with `host` as the Host's text and `tools` as the IDE tools'. */
function stage(home, name, host, tools = 'ruff 1') {
  const root = join(home, name)
  for (const directory of ['app/dist/renderer', 'app/resources/ide/bin', 'app/resources/pdfjs']) mkdirSync(join(root, directory), { recursive: true })
  writeFileSync(join(root, 'rainy-host'), host, { mode: 0o755 })
  writeFileSync(join(root, 'app/resources/ide/bin/ruff'), tools, { mode: 0o755 })
  writeFileSync(join(root, 'app/resources/ide/manifest.json'), '{"version":2}')
  writeFileSync(join(root, 'app/resources/pdfjs/pdf.min.js'), 'pdf')
  writeFileSync(join(root, 'app/dist/renderer/index.html'), 'page')
  writeFileSync(join(root, 'runtime.json'), JSON.stringify({ version: host }))
  return root
}

/** Archives and metadata for one version, split by the installer's rules; the base is xz as stage-linux.py packs it. */
function release(home, root, compression = 'xz') {
  const base = `${root}-base.tar.${compression}`
  const app = `${root}-app.tar.gz`
  execFileSync('tar', [compression === 'xz' ? '-cJf' : '-czf', base, '-C', root, 'app/resources/ide'])
  execFileSync('tar', ['-czf', app, '-C', root, 'rainy-host', 'runtime.json', 'app/dist', 'app/resources/pdfjs'])
  const baseBytes = readFileSync(base)
  const appBytes = readFileSync(app)
  const metadata = { sha256: digestOf(baseBytes), bytes: baseBytes.length, content: contentOf(root), app: { sha256: digestOf(appBytes), bytes: appBytes.length } }
  return { base, app, baseBytes, appBytes, metadata, metadataPath: (() => { const path = `${root}.json`; writeFileSync(path, JSON.stringify(metadata)); return path })() }
}

test('installs the base once and only the application layer for a version whose base did not change', { skip: !linux }, (t) => {
  const { home, owned } = workspace(t)
  const first = release(home, stage(home, 'v1', 'host 1'))
  const missing = join(home, 'not-downloaded.tar.gz')
  assert.deepEqual(python(home, [missing, first.app, first.metadataPath]), { needsArchive: true })
  const one = python(home, [first.base, first.app, first.metadataPath])
  assert.deepEqual(one, { host: join(owned, first.metadata.app.sha256, 'rainy-host') })
  assert.equal(readFileSync(one.host, 'utf8'), 'host 1')

  const second = release(home, stage(home, 'v2', 'host 2'))
  assert.equal(second.metadata.content, first.metadata.content)
  const two = python(home, [missing, second.app, second.metadataPath])
  assert.equal(readFileSync(two.host, 'utf8'), 'host 2')
  const runtime = join(owned, second.metadata.app.sha256)
  assert.equal(readFileSync(join(runtime, 'app/resources/ide/bin/ruff'), 'utf8'), 'ruff 1')
  assert.equal(readFileSync(join(runtime, 'app/resources/pdfjs/pdf.min.js'), 'utf8'), 'pdf')
  assert.ok(lstatSync(join(runtime, 'app/resources/ide')).isSymbolicLink())
  assert.deepEqual(readdirSync(owned).filter(name => name.startsWith('base-')), [`base-${first.metadata.content}`])

  // Changed IDE tools are downloaded again.
  const third = release(home, stage(home, 'v3', 'host 3', 'ruff 2'))
  assert.notEqual(third.metadata.content, first.metadata.content)
  assert.deepEqual(python(home, [missing, third.app, third.metadataPath]), { needsArchive: true })
  assert.throws(() => python(home, [third.base, second.app, third.metadataPath]), /application files do not match/u)
})

test('WSL can add IDE tools after an app-only start, reuse them on upgrade and accept an offline base', { skip: !linux }, t => {
  const { home, owned } = workspace(t)
  const first = release(home, stage(home, 'v1', 'host 1'))
  const metadata = JSON.stringify({ ...first.metadata, deferTools: true })
  const missing = join(home, 'missing')
  const one = python(home, [missing, first.app, metadata])
  const tools = join(owned, first.metadata.app.sha256, 'app/resources/ide/bin/ruff')
  assert.equal(readFileSync(one.host, 'utf8'), 'host 1')
  assert.equal(existsSync(tools), false)
  assert.equal(readdirSync(owned).some(name => name.startsWith('base-')), false)
  assert.deepEqual(python(home, [missing, missing, metadata]), one)
  assert.deepEqual(python(home, ['--tools', first.app, metadata]), { needsArchive: true })
  assert.equal(existsSync(tools), false)
  assert.deepEqual(python(home, ['--tools', first.base, metadata]), one)
  assert.equal(readFileSync(tools, 'utf8'), 'ruff 1')
  assert.deepEqual(python(home, ['--tools', missing, metadata]), one)
  const next = release(home, stage(home, 'v2', 'host 2'))
  python(home, [missing, next.app, JSON.stringify({ ...next.metadata, deferTools: true })])
  assert.equal(readFileSync(join(owned, next.metadata.app.sha256, 'app/resources/ide/bin/ruff'), 'utf8'), 'ruff 1')
  const offline = release(home, stage(home, 'v3', 'host 3', 'ruff 3'))
  python(home, [offline.base, offline.app, JSON.stringify({ ...offline.metadata, deferTools: true })])
  assert.equal(readFileSync(join(owned, offline.metadata.app.sha256, 'app/resources/ide/bin/ruff'), 'utf8'), 'ruff 3')
})

test('SSH uploads only the application, then attaches only the checked IDE archive', { skip: !linux }, t => {
  const { home, owned } = workspace(t)
  const first = release(home, stage(home, 'v1', 'host 1'))
  const metadata = JSON.stringify({ ...first.metadata, deferTools: true })
  assert.deepEqual(python(home, ['--probe', metadata]), { needsApp: true, needsBase: false })
  assert.deepEqual(python(home, ['--probe', first.metadataPath]), { needsApp: true, needsBase: true })
  const one = python(home, ['--fetch', metadata, '[]'], first.appBytes)
  const tools = join(owned, first.metadata.app.sha256, 'app/resources/ide/bin/ruff')
  assert.equal(readFileSync(one.host, 'utf8'), 'host 1')
  assert.equal(existsSync(tools), false)
  assert.deepEqual(python(home, ['--probe', metadata]), one)
  assert.deepEqual(python(home, ['--fetch-tools', metadata, '[]']), { needsArchive: true })
  assert.deepEqual(python(home, ['--receive-tools', metadata], first.baseBytes.subarray(0, 100)), { needsArchive: true })
  assert.equal(existsSync(tools), false)
  assert.deepEqual(python(home, ['--receive-tools', metadata], first.baseBytes), one)
  assert.deepEqual(python(home, ['--fetch-tools', metadata, '[]']), one)
  assert.equal(readFileSync(tools, 'utf8'), 'ruff 1')
  assert.equal(readFileSync(one.host, 'utf8'), 'host 1')
  const next = release(home, stage(home, 'v2', 'host 2', 'ruff 2'))
  assert.throws(() => python(home, ['--receive-tools', next.metadataPath], next.baseBytes), /Install the Rainy application/u)
  assert.equal(readFileSync(tools, 'utf8'), 'ruff 1')
})

test('only an explicit SSH tools request downloads a base, including for an existing Host', { skip: !linux }, async t => {
  const { home, owned } = workspace(t)
  const version = release(home, stage(home, 'v1', 'host 1'))
  const metadata = JSON.stringify({ ...version.metadata, deferTools: true })
  const { createServer } = await import('node:http')
  let requests = 0
  const server = createServer((_request, response) => {
    requests++
    response.end(version.baseBytes)
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  t.after(() => server.close())
  const pieces = JSON.stringify([{ url: 'http://127.0.0.1:' + server.address().port + '/tools', bytes: version.baseBytes.length, sha256: version.metadata.sha256 }])
  const install = (mode, input) => new Promise((resolve, reject) => {
    const child = spawn('python3', [script, mode, metadata, pieces], { env: { ...process.env, HOME: home, NO_PROXY: '*' } })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', chunk => { stdout += chunk })
    child.stderr.on('data', chunk => { stderr += chunk })
    child.once('error', reject)
    child.once('close', code => code === 0 ? resolve(JSON.parse(stdout)) : reject(new Error(stderr)))
    child.stdin.end(input)
  })
  const one = await install('--fetch', version.appBytes)
  assert.equal(requests, 0)
  assert.deepEqual(await install('--fetch-tools'), one)
  assert.equal(requests, 1)
  assert.equal(readFileSync(join(owned, version.metadata.app.sha256, 'app/resources/ide/bin/ruff'), 'utf8'), 'ruff 1')
  assert.deepEqual(await install('--fetch-tools'), one)
  assert.equal(requests, 1)
})

test('unpacks a gzip base, and an xz base with a Python that has no lzma module', { skip: !linux }, (t) => {
  const { home, owned } = workspace(t)
  const gzip = release(home, stage(home, 'gz', 'host gz'), 'gz')
  assert.equal(readFileSync(python(home, [gzip.base, gzip.app, gzip.metadataPath]).host, 'utf8'), 'host gz')
  const xz = release(home, stage(home, 'xz', 'host xz', 'ruff xz'))
  // A Python built without liblzma: the installer hands the archive to the system's xz.
  const noLzma = `import runpy, sys\nsys.modules['lzma'] = None\nsys.argv = sys.argv[1:]\nrunpy.run_path(sys.argv[0], run_name='__main__')`
  const installed = JSON.parse(execFileSync('python3', ['-c', noLzma, script, xz.base, xz.app, xz.metadataPath], { env: { ...process.env, HOME: home }, encoding: 'utf8' }))
  assert.equal(readFileSync(installed.host, 'utf8'), 'host xz')
  assert.equal(readFileSync(join(owned, xz.metadata.app.sha256, 'app/resources/ide/bin/ruff'), 'utf8'), 'ruff xz')
  assert.deepEqual(readdirSync(owned).filter(name => name.startsWith('.install-')), [])
})

test('removes earlier runtimes and unused bases, keeping the current, running, incomplete and linked ones', { skip: !linux }, async (t) => {
  const { home, owned } = workspace(t)
  const first = release(home, stage(home, 'v1', 'host 1'))
  const one = python(home, [first.base, first.app, first.metadataPath])
  const second = release(home, stage(home, 'v2', 'host 2', 'ruff 2'))
  python(home, [second.base, second.app, second.metadataPath])
  const third = release(home, stage(home, 'v3', 'host 3', 'ruff 2'))
  python(home, [join(home, 'none'), third.app, third.metadataPath])
  // A runtime of Rainy 3.6-4.0, which reaches its base through `node`, still running; and one that is not.
  const legacyBase = `base-${digestOf('4.0 base')}`
  mkdirSync(join(owned, legacyBase, 'node/bin'), { recursive: true })
  writeFileSync(join(owned, legacyBase, '.complete'), 'legacy\n')
  const legacy = join(owned, digestOf('4.0 runtime'))
  mkdirSync(join(legacy, 'app'), { recursive: true })
  symlinkSync(`../${legacyBase}/node`, join(legacy, 'node'))
  writeFileSync(join(legacy, '.complete'), 'legacy\n')
  const old = join(owned, digestOf('full runtime'))
  mkdirSync(join(old, 'node/bin'), { recursive: true })
  writeFileSync(join(old, '.complete'), 'old\n')
  const incomplete = join(owned, digestOf('incomplete'))
  mkdirSync(incomplete)
  mkdirSync(join(owned, '.install-abandoned'))
  const outside = mkdtempSync(join(tmpdir(), 'rainy-runtime-outside-'))
  t.after(() => rmSync(outside, { recursive: true, force: true }))
  writeFileSync(join(outside, '.complete'), 'outside\n')
  symlinkSync(outside, join(owned, digestOf('linked')))
  // Version 1 and the 4.0 runtime are still running.
  const sleepers = [join(owned, first.metadata.app.sha256), legacy].map(cwd => spawn('sleep', ['30'], { cwd, stdio: 'ignore' }))
  t.after(() => { for (const sleeper of sleepers) sleeper.kill() })
  await Promise.all(sleepers.map(sleeper => new Promise(resolve => sleeper.once('spawn', resolve))))

  const { removed } = python(home, ['--prune', third.metadataPath])
  assert.deepEqual(removed.sort(), [second.metadata.app.sha256, old.split('/').at(-1), '.install-abandoned'].sort())
  for (const kept of [third.metadata.app.sha256, `base-${third.metadata.content}`, first.metadata.app.sha256, `base-${first.metadata.content}`, legacyBase]) {
    assert.ok(existsSync(join(owned, kept)), kept)
  }
  assert.ok(existsSync(incomplete))
  assert.ok(existsSync(join(outside, '.complete')))
  assert.equal(readFileSync(one.host, 'utf8'), 'host 1')
  assert.deepEqual(python(home, ['--prune', third.metadataPath]), { removed: [] })
})

test('an SSH server takes the application layer on standard input, then the base sent after it or downloaded there', { skip: !linux }, async (t) => {
  const { home, owned } = workspace(t)
  const version = release(home, stage(home, 'v1', 'host 1'))
  const metadata = JSON.stringify(version.metadata)
  assert.deepEqual(python(home, ['--fetch', metadata, '[]'], version.appBytes), { needsArchive: true })
  assert.deepEqual(python(home, ['--receive', metadata], Buffer.concat([version.appBytes, version.baseBytes.subarray(0, 100)])), { needsArchive: true })
  const installed = python(home, ['--receive', metadata], Buffer.concat([version.appBytes, version.baseBytes]))
  assert.equal(installed.host, join(owned, version.metadata.app.sha256, 'rainy-host'))
  assert.deepEqual(python(home, ['--fetch', metadata, '[]'], version.appBytes), installed)

  // The next version with the same base downloads nothing; one with a new base downloads it in verified pieces.
  const next = release(home, stage(home, 'v2', 'host 2'))
  assert.equal(readFileSync(python(home, ['--fetch', JSON.stringify(next.metadata), '[]'], next.appBytes).host, 'utf8'), 'host 2')
  const changed = release(home, stage(home, 'v3', 'host 3', 'ruff 3'))
  const parts = [changed.baseBytes.subarray(0, 50), changed.baseBytes.subarray(50)]
  const { createServer } = await import('node:http')
  const server = createServer((request, response) => { response.end(parts[Number(request.url.slice(1))]) })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  t.after(() => server.close())
  const url = `http://127.0.0.1:${server.address().port}/`
  const pieces = JSON.stringify(parts.map((part, index) => ({ url: url + index, bytes: part.length, sha256: digestOf(part) })))
  const child = spawn('python3', [script, '--fetch', JSON.stringify(changed.metadata), pieces], { env: { ...process.env, HOME: home, NO_PROXY: '*' } })
  let stdout = ''
  let stderr = ''
  child.stdout.on('data', data => { stdout += data })
  child.stderr.on('data', data => { stderr += data })
  child.stdin.end(changed.appBytes)
  await new Promise(resolve => child.once('close', resolve))
  assert.equal(readFileSync(join(owned, changed.metadata.app.sha256, 'app/resources/ide/bin/ruff'), 'utf8'), 'ruff 3')
  assert.equal(readFileSync(JSON.parse(stdout).host, 'utf8'), 'host 3')
  assert.match(stderr, new RegExp(`RAINY_PROGRESS ${changed.baseBytes.length} ${changed.baseBytes.length}`))
  assert.deepEqual(readdirSync(owned).filter(name => name.startsWith('.download-')), [])
})
