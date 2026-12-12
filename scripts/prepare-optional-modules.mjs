/** Describe the components that the carrier downloads on demand and split newly built archives into release pieces. */
import { cp, lstat, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { basename, join, resolve } from 'node:path'
import * as tar from 'tar'
import { fileDigest, isMainEntry, parseFlagPairs } from './lib/common.mjs'
import { packReleaseAssets } from './release-assets.mjs'

async function digest(path) {
  const { bytes, digest: sha256 } = await fileDigest(path)
  return { bytes, sha256 }
}

async function unpackedBytes(archive) {
  let total = 0
  await tar.t({ file: archive, strict: true, onReadEntry(entry) {
    // Links in the Linux runtime occupy no space of their own.
    if (entry.type === 'File') total += entry.size
  } })
  return total
}

/**
 * Every directory and file under `entries`, in the order the archive holds them, which is tar 7's: breadth first (the
 * entries as given, then each folder's contents queued behind everything already listed), siblings compared by their
 * upper-case names (the order NTFS lists a folder in). tar 8 walks folders in another order, and a reordered archive
 * has another digest, which makes everyone who installed the module download it again.
 * @param {string} cwd Folder the entries are relative to.
 * @param {string[]} entries Top-level entries, kept in this order.
 * @returns {Promise<string[]>} Paths to pass to tar with `noDirRecurse`.
 */
async function archiveOrder(cwd, entries) {
  const paths = [...entries]
  const upper = name => name.toUpperCase()
  for (let next = 0; next < paths.length; next += 1) {
    const path = paths[next]
    if (!(await lstat(join(cwd, path))).isDirectory()) continue
    const names = (await readdir(join(cwd, path))).sort((a, b) => upper(a) < upper(b) ? -1 : upper(a) > upper(b) ? 1 : 0)
    paths.push(...names.map(name => `${path}/${name}`))
  }
  return paths
}

/** Write a gzipped tar of `entries` in `archiveOrder`, with no owner names and a fixed time, so a rebuild matches. */
async function packTar(cwd, file, entries, gzip = true) {
  await tar.c({ cwd, file, gzip, portable: true, mtime: new Date(0), noDirRecurse: true }, await archiveOrder(cwd, entries))
}

/**
 * Write the signed-resource descriptor for the editor's Windows tools (ide-python: Ruff, ty and debugpy; ide-web:
 * TypeScript and js-debug), PHP, autosci (the research pipeline), the Linux runtime base and the offline Ubuntu
 * development packages, each published in pieces of this release.
 * @param {{appDirectory:string,releaseVersion:string,pieces:string,output:string}} options Locations and identity.
 * @returns {Promise<{modules:object[],uploads:string[]}>} Descriptor entries and the piece files to upload.
 */
export async function prepareOptionalModules(options) {
  const app = resolve(options.appDirectory)
  const baseUrl = `https://github.com/RainyMarks/Rainy/releases/download/v${options.releaseVersion}-resources/`
  const scratch = await mkdtemp(join(tmpdir(), 'rainy-modules-'))
  const uploads = []
  try {
    // The Windows IDE tools of prepare-ide-tools.py, split by language; each keeps the licenses and the manifest.
    const tools = join(app, 'runtime/ide-windows')
    const toolManifest = JSON.parse(await readFile(join(tools, 'manifest.json'), 'utf8'))
    if (toolManifest.version !== 2 || toolManifest.platform !== 'win32-x64') throw new Error('runtime/ide-windows holds no Windows IDE tools')
    const licenses = (await readdir(join(tools, 'licenses'))).sort()
    const pythonLicenses = licenses.filter(name => /^(ruff|ty)-/u.test(name)).map(name => `licenses/${name}`)
    const webLicenses = licenses.filter(name => !/^(ruff|ty)-/u.test(name)).map(name => `licenses/${name}`)
    const toolArchive = (name, entries) => packTar(tools, join(scratch, name), entries)
    await toolArchive('ide-python.tar.gz', ['bin', 'python', ...pythonLicenses, 'manifest.json'])
    await toolArchive('ide-web.tar.gz', ['typescript', 'js-debug', ...webLicenses, 'manifest.json'])
    const php = join(app, 'runtime/component-stage/windows-basic/php')
    const names = (await readdir(php)).filter(name => name !== 'dev').sort()
    await packTar(php, join(scratch, 'php.tar.gz'), names)
    // autosci, the research pipeline: the package, its example task and documents, without its tests and without what
    // local runs leave behind. Its version is this release's.
    const autosci = join(scratch, 'autosci-stage')
    const autosciEntries = ['autosci', 'examples', 'docs', 'README.md', 'README.zh.md']
    const leftover = name => name === '__pycache__' || name === 'runs' || name === 'results' || name.endsWith('.pyc')
    for (const entry of autosciEntries) {
      await cp(join(app, 'autosci', entry), join(autosci, entry), { recursive: true, filter: source => !leftover(basename(source)) })
    }
    const init = join(autosci, 'autosci', '__init__.py')
    const initText = await readFile(init, 'utf8')
    if (!/^__version__ = "dev"$/mu.test(initText)) throw new Error('autosci/__init__.py does not hold __version__ = "dev"')
    await writeFile(init, initText.replace(/^__version__ = "dev"$/mu, `__version__ = "${options.releaseVersion}"`))
    await packTar(autosci, join(scratch, 'autosci.tar.gz'), autosciEntries)
    // The .deb files are compressed already; the archive only bundles them with their manifest.
    const devPackages = join(app, 'resources/ide/system-packages')
    await packTar(devPackages, join(scratch, 'linux-dev-packages.tar.gz'), (await readdir(devPackages)).sort(), { level: 1 })
    const linuxRuntime = join(app, 'runtime/linux-runtime.tar.xz')
    const linuxMetadata = JSON.parse(await readFile(join(app, 'runtime/linux-runtime.json'), 'utf8'))
    const linux = await digest(linuxRuntime)
    if (linux.bytes !== linuxMetadata.bytes || linux.sha256 !== linuxMetadata.sha256) throw new Error('linux-runtime.json does not describe the staged archive')
    if (!Number.isSafeInteger(linuxMetadata.unpackedBytes)) throw new Error('linux-runtime.json does not record the unpacked size')
    const linuxApp = await digest(join(app, 'runtime/linux-app.tar.gz'))
    if (linuxApp.bytes !== linuxMetadata.app?.bytes || linuxApp.sha256 !== linuxMetadata.app?.sha256) throw new Error('linux-runtime.json does not describe the staged application layer')
    const published = async (id, sourceRoot, file) => {
      const transport = await packReleaseAssets({ sourceRoot, outputDirectory: join(options.pieces, id),
        files: [{ path: file, category: 'offline' }], releaseVersion: options.releaseVersion, baseUrl })
      const entry = transport.files[0]
      uploads.push(...entry.pieces.map(piece => join(options.pieces, id, piece.file)))
      return { file, bytes: entry.bytes, sha256: entry.sha256, baseUrl, pieces: entry.pieces }
    }
    await mkdir(options.pieces, { recursive: true })
    const modules = [
      { id: 'ide-python', kind: 'directory', ...await published('ide-python', scratch, 'ide-python.tar.gz'),
        unpackedBytes: await unpackedBytes(join(scratch, 'ide-python.tar.gz')) },
      { id: 'ide-web', kind: 'directory', ...await published('ide-web', scratch, 'ide-web.tar.gz'),
        unpackedBytes: await unpackedBytes(join(scratch, 'ide-web.tar.gz')) },
      { id: 'php', kind: 'directory', ...await published('php', scratch, 'php.tar.gz'), unpackedBytes: await unpackedBytes(join(scratch, 'php.tar.gz')) },
      { id: 'autosci', kind: 'directory', ...await published('autosci', scratch, 'autosci.tar.gz'),
        unpackedBytes: await unpackedBytes(join(scratch, 'autosci.tar.gz')) },
      { id: 'linux-runtime', kind: 'file', ...await published('linux-runtime', join(app, 'runtime'), 'linux-runtime.tar.xz'),
        unpackedBytes: linuxMetadata.unpackedBytes },
      // The application layer of WSL and SSH Hosts: downloaded when a version is not installed there yet.
      { id: 'linux-app', kind: 'file', ...await published('linux-app', join(app, 'runtime'), 'linux-app.tar.gz'),
        unpackedBytes: await unpackedBytes(join(app, 'runtime/linux-app.tar.gz')) },
      { id: 'linux-dev-packages', kind: 'directory', ...await published('linux-dev-packages', scratch, 'linux-dev-packages.tar.gz'),
        unpackedBytes: await unpackedBytes(join(scratch, 'linux-dev-packages.tar.gz')) },
    ].map(({ id, kind, file, bytes, sha256, unpackedBytes: unpacked, baseUrl: location, pieces }) =>
      ({ id, kind, file, bytes, sha256, unpackedBytes: unpacked, baseUrl: location, pieces }))
    await writeFile(options.output, JSON.stringify({ version: 1, modules }, null, 2) + '\n')
    return { modules, uploads }
  } finally { await rm(scratch, { recursive: true, force: true }) }
}

if (isMainEntry(import.meta.url)) {
  const usage = 'Usage: prepare-optional-modules.mjs --version VERSION --pieces DIR [--output FILE]'
  const values = parseFlagPairs(process.argv.slice(2), ['--version', '--pieces', '--output'], usage)
  if (!values['--version'] || !values['--pieces']) throw new Error(usage)
  const app = resolve(import.meta.dirname, '..')
  const result = await prepareOptionalModules({ appDirectory: app, releaseVersion: values['--version'], pieces: resolve(values['--pieces']),
    output: resolve(values['--output'] ?? join(app, 'runtime/optional-modules.json')) })
  console.log(JSON.stringify({ modules: result.modules.map(module => `${module.id} ${module.bytes}`), uploads: result.uploads }, null, 2))
}
