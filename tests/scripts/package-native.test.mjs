/** The checks scripts/package-native.mjs makes before it stages, signs and packages a release. */
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createPublicKey, generateKeyPairSync } from 'node:crypto'
import { existsSync } from 'node:fs'
import { readFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { SHIPPED_LICENSE_FILES, carriedKeys, coffSymbols, compareHistory, deletablePath, linkedCrates, parseHistory, payloadPaths, releaseMismatches,
  tarMember, uninstallList, versionStrings, windowsToolchainTarget } from '../../scripts/package-native.mjs'

test('reads the COFF symbol count only from a complete Windows x64 header', () => {
  const image = Buffer.alloc(152)
  image.write('MZ')
  image.writeUInt32LE(128, 60)
  image.write('PE', 128)
  image.writeUInt16LE(0x8664, 132)
  assert.equal(coffSymbols(image), 0)
  image.writeUInt32LE(41, 144)
  assert.equal(coffSymbols(image), 41)
  assert.throws(() => coffSymbols(image.subarray(0, 142)), /Windows x64/)
  image.writeUInt16LE(0x14c, 132)
  assert.throws(() => coffSymbols(image), /Windows x64/)
})

/** A VERSIONINFO node: wLength, wValueLength, wType, the key, and the value and children on 32-bit boundaries. */
function versionNode(key, value, children = []) {
  const text = typeof value === 'string'
  const pad = length => Buffer.alloc((4 - (length % 4)) % 4)
  let node = Buffer.concat([Buffer.alloc(6), Buffer.from(`${key}\0`, 'utf16le')])
  node = Buffer.concat([node, pad(node.length), text ? Buffer.from(`${value}\0`, 'utf16le') : value])
  for (const child of children) node = Buffer.concat([node, pad(node.length), child])
  node.writeUInt16LE(node.length, 0)
  node.writeUInt16LE(text ? value.length + 1 : value.length, 2)
  node.writeUInt16LE(text ? 1 : 0, 4)
  return node
}

function versionResource(fileVersion, productVersion) {
  const fixed = Buffer.alloc(52)
  fixed.writeUInt32LE(0xfeef04bd, 0)
  const strings = versionNode('StringFileInfo', Buffer.alloc(0), [versionNode('040904B0', Buffer.alloc(0), [
    versionNode('CompanyName', 'RainyMarks'), versionNode('FileVersion', fileVersion), versionNode('ProductVersion', productVersion)])])
  return versionNode('VS_VERSION_INFO', fixed, [strings])
}

test('reads FileVersion and ProductVersion from the version resource only', () => {
  const decoy = Buffer.from('FileVersion\0 9.9.9\0', 'utf16le')
  const exe = Buffer.concat([Buffer.alloc(13, 7), decoy, versionResource('4.0.0', '4.0.0-beta.1'), Buffer.alloc(9)])
  assert.deepEqual(versionStrings(exe), { fileVersion: '4.0.0', productVersion: '4.0.0-beta.1' })
  assert.throws(() => versionStrings(Buffer.concat([decoy, Buffer.alloc(64)])), /one version resource, found 0/u)
})

test('a release needs every input of its own version', () => {
  const inputs = version => ({
    host: { version: 2, host: version },
    linux: { version },
    exe: { fileVersion: version, productVersion: version },
    modules: { modules: [
      { id: 'php', baseUrl: `https://github.com/RainyMarks/Rainy/releases/download/v${version}-resources/` },
    ] },
  })
  assert.deepEqual(releaseMismatches('4.0.0', inputs('4.0.0')), [])
  const problems = releaseMismatches('4.0.0', inputs('3.9.1'))
  assert.equal(problems.length, 4)
  assert.match(problems.join('\n'), /windows-host.*3\.9\.1/u)
  assert.match(problems.join('\n'), /linux-runtime\.json is for 3\.9\.1/u)
  assert.match(problems.join('\n'), /Rainy\.exe is 3\.9\.1/u)
  assert.match(problems.join('\n'), /downloads php from .*v3\.9\.1-resources/u)
  assert.equal(releaseMismatches('4.0.0', { ...inputs('4.0.0'), host: { version: 2 }, linux: {} }).length, 2)
  assert.equal(releaseMismatches('4.0.0', { ...inputs('4.0.0'), exe: { fileVersion: '4.0.0' } }).length, 1)
  // No module keeps an older release's files any more (4.2 let Strata download from v1.0.0-resources).
  const old = { id: 'strata', baseUrl: 'https://github.com/RainyMarks/RainyAgent/releases/download/v1.0.0-resources/' }
  assert.match(releaseMismatches('4.0.0', { ...inputs('4.0.0'), modules: { modules: [old] } }).join('\n'), /downloads strata from/u)
})

test('finds the raw release keys an executable carries', () => {
  const pem = () => generateKeyPairSync('ed25519').publicKey.export({ format: 'pem', type: 'spki' })
  const [first, second] = [pem(), pem()]
  const raw = createPublicKey(first).export({ format: 'der', type: 'spki' }).subarray(-32)
  const keyring = { version: 1, keys: { aaa: first, bbb: second } }
  assert.deepEqual(carriedKeys(Buffer.concat([Buffer.alloc(100, 1), raw, Buffer.alloc(5)]), keyring), ['aaa'])
  assert.deepEqual(carriedKeys(Buffer.alloc(200, 1), keyring), [])
})

function tarEntry(name, data, { prefix = '', type = '0', magic = 'ustar\0' } = {}) {
  const header = Buffer.alloc(512)
  header.write(name, 0, 'utf8')
  header.write(`${data.length.toString(8).padStart(11, '0')}\0`, 124, 'latin1')
  header.write(type, 156, 'latin1')
  header.write(magic, 257, 'latin1')
  if (prefix) header.write(prefix, 345, 'utf8')
  return Buffer.concat([header, data, Buffer.alloc((512 - (data.length % 512)) % 512)])
}

test('takes one regular file out of a tar archive', () => {
  const archive = Buffer.concat([
    tarEntry('7zip/', Buffer.alloc(0), { type: '5' }),
    tarEntry('7zip/bin/7za.exe', Buffer.from('decoy'), { type: '2' }),
    tarEntry('./7zip/LICENSE.txt', Buffer.alloc(700, 65)),
    tarEntry('bin/7za.exe', Buffer.from('MZ seven'), { prefix: '7zip' }),
    Buffer.alloc(1024),
  ])
  assert.equal(tarMember(archive, '7zip/bin/7za.exe').toString(), 'MZ seven')
  assert.equal(tarMember(archive, '7zip/LICENSE.txt').length, 700)
  assert.throws(() => tarMember(archive, '7zip/bin/7z.dll'), /not in the tar archive/u)
  // A GNU header keeps other data where ustar has the prefix.
  const gnu = Buffer.concat([tarEntry('7za.exe', Buffer.from('gnu'), { prefix: 'junk', magic: 'ustar  \0' }), Buffer.alloc(1024)])
  assert.equal(tarMember(gnu, '7za.exe').toString(), 'gnu')
})

test('setup deletes what an earlier 4.x shipped and this one does not', () => {
  const history = parseHistory('# comment\r\nRainyAgent.exe\nLICENSE.upstream\nresources\\\nlicenses\\\nlicenses\\crates.txt\nresources\\old.json\n')
  const entries = [
    { path: 'RainyAgent.exe', directory: false }, { path: 'resources', directory: true }, { path: 'resources\\windows-host', directory: true },
    { path: 'resources\\windows-host\\runtime.json', directory: false }, { path: 'resources\\New.json', directory: false },
  ]
  const payload = payloadPaths(entries)
  assert.deepEqual(payload, ['RainyAgent.exe', 'resources\\', 'resources\\New.json'])
  const { retired, added } = compareHistory(history, ['rainyagent.exe', ...payload.slice(1)])
  assert.deepEqual(retired, ['LICENSE.upstream', 'licenses\\', 'licenses\\crates.txt', 'resources\\old.json'])
  assert.deepEqual(added, ['resources\\New.json'])
  const include = uninstallList(entries, '4.1.0', retired)
  const macro = include.slice(include.indexOf('!macro rainyRemoveRetired'))
  assert.match(macro, /rainyDeleteFile "\$INSTDIR\\LICENSE\.upstream"/u)
  assert.match(macro, /rainyDeleteFile "\$INSTDIR\\licenses\\crates\.txt"/u)
  assert.match(macro, /RMDir "\$INSTDIR\\licenses"\n!macroend/u)
  assert.doesNotMatch(include, /windows-host\\runtime/u)
})

test('shipped-files.txt holds only paths setup may delete', () => {
  for (const path of ['RainyAgent.exe', 'resources\\icon.ico', 'licenses\\']) assert.ok(deletablePath(path), path)
  for (const path of ['C:\\Windows\\x.dll', '\\x', '..\\x', 'resources\\..\\..\\x', 'resources\\windows-host\\host.js', 'runtime\\wsl',
    'Tools\\x', '.rainy-toolpack\\x', 'locales\\*.pak', 'a/b', 'Uninstall RainyAgent.exe', 'a\\\\b']) {
    assert.ok(!deletablePath(path), path)
  }
  assert.throws(() => parseHistory('resources\\windows-host\\x\n'), /may not delete/u)
})

test('lists the registry crates the executable links, not build or dev dependencies', () => {
  const crate = (name, source = 'registry+https://github.com/rust-lang/crates.io-index') => ({ id: name, name, version: '1.0.0', source })
  const normal = pkg => ({ pkg, dep_kinds: [{ kind: null, target: null }] })
  const metadata = {
    packages: [crate('rainy', null), crate('rainy-carrier', null), crate('serde'), crate('cc'), crate('tempfile'), crate('itoa'), crate('unused')],
    resolve: { nodes: [
      { id: 'rainy', deps: [normal('rainy-carrier'), { pkg: 'cc', dep_kinds: [{ kind: 'build', target: null }] },
        { pkg: 'tempfile', dep_kinds: [{ kind: 'dev', target: null }] }] },
      { id: 'rainy-carrier', deps: [normal('serde')] },
      { id: 'serde', deps: [normal('itoa')] },
      { id: 'cc', deps: [] }, { id: 'tempfile', deps: [] }, { id: 'itoa', deps: [] }, { id: 'unused', deps: [] },
    ] },
  }
  assert.deepEqual(linkedCrates(metadata).map(item => item.name), ['itoa', 'serde'])
  // A registry crate copied into native/vendor and patched in is listed; a workspace crate is not.
  metadata.packages.push({ ...crate('gpui-pre', null), manifest_path: 'C:\\r\\native\\vendor\\gpui-pre\\Cargo.toml' })
  metadata.resolve.nodes[1].deps.push(normal('gpui-pre'))
  metadata.resolve.nodes.push({ id: 'gpui-pre', deps: [] })
  assert.deepEqual(linkedCrates(metadata).map(item => item.name), ['gpui-pre', 'itoa', 'serde'])
  metadata.packages.push(crate('gitdep', 'git+https://example.com/x'))
  metadata.resolve.nodes[2].deps.push(normal('gitdep'))
  metadata.resolve.nodes.push({ id: 'gitdep', deps: [] })
  assert.throws(() => linkedCrates(metadata), /only registry crates/u)
})

test('releaseMismatches catches linux-runtime and linux-app digest or size drift against linux-runtime.json', () => {
  const baseUrl = 'https://github.com/RainyMarks/Rainy/releases/download/v5.0.0-resources/'
  const matched = {
    host: { version: 2, host: '5.0.0' },
    linux: { version: '5.0.0', sha256: 'a'.repeat(64), bytes: 100, unpackedBytes: 300, app: { sha256: 'b'.repeat(64), bytes: 50 } },
    exe: { fileVersion: '5.0.0', productVersion: '5.0.0' },
    modules: { modules: [
      { id: 'linux-runtime', baseUrl, sha256: 'a'.repeat(64), bytes: 100, unpackedBytes: 300 },
      { id: 'linux-app', baseUrl, sha256: 'b'.repeat(64), bytes: 50 },
    ] },
  }
  assert.deepEqual(releaseMismatches('5.0.0', matched), [])

  const driftedBase = structuredClone(matched)
  driftedBase.modules.modules[0].sha256 = 'c'.repeat(64)
  assert.match(releaseMismatches('5.0.0', driftedBase).join('\n'), /linux-runtime digest or size differs/u)

  const driftedUnpacked = structuredClone(matched)
  driftedUnpacked.modules.modules[0].unpackedBytes = 999
  assert.match(releaseMismatches('5.0.0', driftedUnpacked).join('\n'), /linux-runtime digest or size differs/u)

  const driftedApp = structuredClone(matched)
  driftedApp.modules.modules[1].bytes = 51
  assert.match(releaseMismatches('5.0.0', driftedApp).join('\n'), /linux-app digest or size differs/u)
})

test('windowsToolchainTarget selects the Windows target regardless of array order', () => {
  assert.equal(windowsToolchainTarget('[toolchain]\ntargets = ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-gnu"]\n'), 'x86_64-pc-windows-gnu')
  assert.equal(windowsToolchainTarget('[toolchain]\ntargets = [\n  "x86_64-pc-windows-gnu",\n  "x86_64-unknown-linux-gnu",\n]\n'), 'x86_64-pc-windows-gnu')
  assert.throws(() => windowsToolchainTarget('[toolchain]\ntargets = ["x86_64-unknown-linux-gnu"]\n'), /no Windows target/u)
})

test('packaged license files ship GPL-3.0-only with NOTICE and TRADEMARKS.md and retire LICENSE.Rainy on upgrade', async () => {
  const repoRoot = resolve(import.meta.dirname, '../..')
  assert.deepEqual(SHIPPED_LICENSE_FILES, ['LICENSE', 'NOTICE', 'TRADEMARKS.md', 'LICENSE.upstream'])
  assert.equal(existsSync(join(repoRoot, 'LICENSE.Rainy')), false)
  for (const name of [...SHIPPED_LICENSE_FILES, 'THIRD_PARTY_NOTICES.md']) {
    assert.equal(existsSync(join(repoRoot, name)), true, `${name} must exist at repository root`)
  }
  const licenseText = await readFile(join(repoRoot, 'LICENSE'), 'utf8')
  assert.match(licenseText, /^\s*GNU GENERAL PUBLIC LICENSE\n\s*Version 3, 29 June 2007\n/u)
  const noticeText = await readFile(join(repoRoot, 'NOTICE'), 'utf8')
  assert.match(noticeText, /GPL-3\.0-only/u)
  assert.match(noticeText, /Section 7\(b\)/u)
  assert.match(noticeText, /Section 7\(c\)/u)
  assert.match(noticeText, /Section 7\(e\)/u)
  assert.match(noticeText, /Copyright \(c\) 2026 DeepSeek/u)
  const pkg = JSON.parse(await readFile(join(repoRoot, 'package.json'), 'utf8'))
  assert.equal(pkg.license, 'GPL-3.0-only')

  const stageLinux = await readFile(join(repoRoot, 'scripts/stage-linux.py'), 'utf8')
  assert.doesNotMatch(stageLinux, /LICENSE\.Rainy/u)
  for (const name of [...SHIPPED_LICENSE_FILES, 'THIRD_PARTY_NOTICES.md']) {
    assert.ok(stageLinux.includes(`'${name}'`), `scripts/stage-linux.py must ship ${name}`)
  }

  const history = parseHistory(await readFile(join(repoRoot, 'native/installer/shipped-files.txt'), 'utf8'))
  const currentEntries = [
    ...SHIPPED_LICENSE_FILES, 'THIRD_PARTY_NOTICES.md', 'RainyAgent.exe', 'WebView2Loader.dll',
  ].map(path => ({ path, directory: false }))
  const { retired } = compareHistory(history, payloadPaths(currentEntries))
  assert.ok(retired.includes('LICENSE.Rainy'), 'shipped-files.txt must keep LICENSE.Rainy so upgrades remove it')
  const include = uninstallList(currentEntries, '5.0.0', retired)
  assert.match(include.slice(include.indexOf('!macro rainyRemoveRetired')), /rainyDeleteFile "\$INSTDIR\\LICENSE\.Rainy"/u)
})
