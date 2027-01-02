/** Hex view of a file of any size: virtual rows over range reads, selection, offsets, inspector and copy formats; and
 *  the file read as text in an encoding the editor does not open, as 3.x's 以文本打开 did. */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react'
import { fileSizeText, isComposingKey, toast, writeClipboard } from '../../ui/index.ts'
import { ByteSource, FileChangedError } from './byte-source.ts'
import { asciiByte, decodeText, formatBytes, formatOffset, guessEncoding, hexByte, HEX_ROW_BYTES, inspectBytes, parseOffset, TEXT_ENCODINGS,
  type CopyFormat, type TextEncoding } from './hex-format.ts'
import { loadFailure, type LoadFailure } from './load-errors.ts'
import { useViewerT } from './messages.ts'
import { detectSignature, type FileSignature } from './signature.ts'
import { ToolActions, useNarrow, type ToolAction } from './ToolActions.tsx'
import css from './Viewers.module.css'

const ROW_HEIGHT = 20
/** Browsers cap element heights near 33 million pixels; taller files scroll through a scaled spacer. */
const MAX_SPACER = 8_000_000
const MAX_COPY = 1024 * 1024
const COLUMNS = Array.from({ length: HEX_ROW_BYTES }, (_unused, index) => index)
/** The most the text view decodes; a larger file shows its beginning. */
const TEXT_LIMIT = 4 * 1024 * 1024
const ENCODING_NAMES: Readonly<Record<TextEncoding, string>> = {
  'utf-8': 'UTF-8', gb18030: 'GB18030 (GBK)', big5: 'Big5', shift_jis: 'Shift_JIS', 'euc-kr': 'EUC-KR', 'utf-16le': 'UTF-16 LE', 'utf-16be': 'UTF-16 BE',
  'windows-1252': 'Windows-1252',
}

interface Selection { readonly anchor: number; readonly focus: number }

/**
 * @param props.url Byte route URL of one observed version.
 * @param props.size File size of that version.
 * @param props.onChanged The file changed on disk; the owner reloads it.
 * @param props.onBack Return to the tab's own view, when it has one besides hex.
 * @returns The viewer.
 */
export function HexViewer({ url, size, onChanged, onBack }: {
  url: string
  size: number
  onChanged: () => void
  onBack?: (() => void) | undefined
}): JSX.Element {
  const t = useViewerT()
  const narrow = useNarrow()
  const source = useMemo(() => new ByteSource(url, size), [url, size])
  const scroller = useRef<HTMLDivElement | null>(null)
  const [scrollerEl, setScrollerEl] = useState<HTMLDivElement | null>(null)
  const bindScroller = useCallback((element: HTMLDivElement | null) => {
    scroller.current = element
    setScrollerEl(element)
  }, [])
  const gotoInput = useRef<HTMLInputElement>(null)
  const dragging = useRef(false)
  const [, setLoaded] = useState(0)
  const [scrollTop, setScrollTop] = useState(0)
  const [height, setHeight] = useState(400)
  const [selection, setSelection] = useState<Selection | undefined>()
  const [inspected, setInspected] = useState<Uint8Array | undefined>()
  const [littleEndian, setLittleEndian] = useState(true)
  const [signature, setSignature] = useState<FileSignature | null | undefined>()
  const [error, setError] = useState<LoadFailure | undefined>()
  /** The encoding the file's start suggests, offered first. */
  const [guess, setGuess] = useState<TextEncoding>('utf-8')
  /** The file shown as text in an encoding instead of as bytes, once decoded. */
  const [text, setText] = useState<{ encoding: TextEncoding; value?: string | undefined } | undefined>()

  const isAbort = (failure: unknown): boolean => failure instanceof Error && failure.name === 'AbortError'
  const fail = (failure: unknown): void => {
    if (isAbort(failure)) return
    if (failure instanceof FileChangedError) { onChanged(); return }
    setError(loadFailure(failure, t))
  }

  useEffect(() => {
    setSelection(undefined); setSignature(undefined); setError(undefined); setText(undefined); setScrollTop(0)
    if (scroller.current !== null) scroller.current.scrollTop = 0
    const controller = new AbortController()
    void source.read(0, 4096, controller.signal).then((head) => {
      if (controller.signal.aborted) return
      setSignature(detectSignature(head) ?? null)
      setGuess(guessEncoding(head))
    }).catch((failure: unknown) => { if (!controller.signal.aborted) fail(failure) })
    return () => { controller.abort() }
  // `fail` is a new function on every render.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source])

  useEffect(() => {
    if (scrollerEl === null) return
    const measure = (): void => { setHeight(scrollerEl.clientHeight || 400) }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(scrollerEl)
    return () => { observer.disconnect() }
  }, [scrollerEl])

  // Restore scroll position when returning from the decoded text view to the hex grid.
  useLayoutEffect(() => {
    if (scrollerEl !== null) scrollerEl.scrollTop = scrollTop
  // Only re-sync DOM scrollTop when the scroller node remounts.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scrollerEl])

  useEffect(() => {
    if (text === undefined || text.value !== undefined) return
    const controller = new AbortController()
    const encoding = text.encoding
    void source.read(0, Math.min(size, TEXT_LIMIT), controller.signal).then((bytes) => {
      if (!controller.signal.aborted) setText({ encoding, value: decodeText(bytes, encoding, size <= TEXT_LIMIT) })
    }, (failure: unknown) => { if (!controller.signal.aborted) fail(failure) })
    return () => { controller.abort() }
  // `fail` is a new function on every render.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source, size, text])
  const encodings = [guess, ...TEXT_ENCODINGS.filter(encoding => encoding !== guess)]

  const rows = Math.max(1, Math.ceil(size / HEX_ROW_BYTES))
  const total = rows * ROW_HEIGHT
  const scaled = total > MAX_SPACER
  const spacerHeight = scaled ? MAX_SPACER : total
  const maxDomScroll = Math.max(1, spacerHeight - height)
  const maxRealScroll = Math.max(0, total - height)
  const realScrollTop = scaled ? Math.min(maxRealScroll, (scrollTop / maxDomScroll) * maxRealScroll) : scrollTop
  const firstRow = Math.min(rows - 1, Math.max(0, Math.floor(realScrollTop / ROW_HEIGHT)))
  const lastRow = Math.min(rows, firstRow + Math.ceil(height / ROW_HEIGHT) + 2)

  useEffect(() => {
    const controller = new AbortController()
    void source.load(firstRow * HEX_ROW_BYTES, (lastRow - firstRow) * HEX_ROW_BYTES, controller.signal)
      .then(() => { if (!controller.signal.aborted) setLoaded(value => value + 1) }, (failure: unknown) => { if (!controller.signal.aborted) fail(failure) })
    return () => { controller.abort() }
  // `fail` is a new function on every render.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source, firstRow, lastRow])

  const start = selection === undefined ? undefined : Math.min(selection.anchor, selection.focus)
  const end = selection === undefined ? undefined : Math.max(selection.anchor, selection.focus)
  useEffect(() => {
    if (start === undefined) { setInspected(undefined); return }
    const controller = new AbortController()
    void source.read(start, 8, controller.signal).then((bytes) => { if (!controller.signal.aborted) setInspected(bytes) }, (failure: unknown) => { if (!controller.signal.aborted) fail(failure) })
    return () => { controller.abort() }
  // `fail` is a new function on every render.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source, start])

  const reveal = (offset: number): void => {
    const element = scroller.current
    if (element === null) return
    const row = Math.floor(offset / HEX_ROW_BYTES)
    const visibleRows = Math.max(1, Math.floor(height / ROW_HEIGHT) - 1)
    if (row >= firstRow && row < firstRow + visibleRows) return
    const targetReal = Math.min(maxRealScroll, Math.max(0, (row - Math.floor(visibleRows / 3)) * ROW_HEIGHT))
    element.scrollTop = scaled ? (maxRealScroll === 0 ? 0 : (targetReal / maxRealScroll) * maxDomScroll) : targetReal
  }
  const select = (anchor: number, focus = anchor): void => {
    const clamp = (value: number): number => Math.min(Math.max(0, size - 1), Math.max(0, value))
    setSelection({ anchor: clamp(anchor), focus: clamp(focus) })
    reveal(clamp(focus))
  }

  const offsetAt = (event: MouseEvent<HTMLElement>): number | undefined => {
    const value = (event.target as HTMLElement).closest<HTMLElement>('[data-offset]')?.dataset.offset
    return value === undefined ? undefined : Number(value)
  }
  const onMouseDown = (event: MouseEvent<HTMLDivElement>): void => {
    const offset = offsetAt(event)
    if (offset === undefined || event.button !== 0) return
    event.preventDefault()
    scroller.current?.focus()
    dragging.current = true
    setSelection(previous => ({ anchor: event.shiftKey && previous !== undefined ? previous.anchor : offset, focus: offset }))
  }
  const onMouseMove = (event: MouseEvent<HTMLDivElement>): void => {
    if (!dragging.current || (event.buttons & 1) === 0) { dragging.current = false; return }
    const offset = offsetAt(event)
    if (offset !== undefined) setSelection(previous => previous === undefined ? undefined : { anchor: previous.anchor, focus: offset })
  }

  const copy = async (format: CopyFormat): Promise<void> => {
    if (start === undefined || end === undefined) return
    if (end - start + 1 > MAX_COPY) { toast(t('hexCopyLimit'), { tone: 'error' }); return }
    try {
      if (await writeClipboard(formatBytes(await source.read(start, end - start + 1), format), { quiet: true })) toast(t('hexCopied'), { tone: 'success' })
      else toast(t('copyFailed'), { tone: 'error' })
    } catch (failure) { fail(failure) }
  }

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    const page = Math.max(1, Math.floor(height / ROW_HEIGHT) - 1) * HEX_ROW_BYTES
    const focus = selection?.focus ?? 0
    const moves: Record<string, number | undefined> = {
      ArrowLeft: focus - 1, ArrowRight: focus + 1, ArrowUp: focus - HEX_ROW_BYTES, ArrowDown: focus + HEX_ROW_BYTES,
      PageUp: focus - page, PageDown: focus + page,
      Home: event.ctrlKey ? 0 : focus - (focus % HEX_ROW_BYTES), End: event.ctrlKey ? size - 1 : focus - (focus % HEX_ROW_BYTES) + HEX_ROW_BYTES - 1,
    }
    if (event.key in moves && size > 0) {
      event.preventDefault()
      const next = moves[event.key]!
      select(event.shiftKey && selection !== undefined ? selection.anchor : next, next)
      return
    }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'c') { event.preventDefault(); void copy('hex'); return }
    if (event.key === 'Escape') setSelection(undefined)
  }

  const goto = (text: string): void => {
    const offset = parseOffset(text)
    if (offset === undefined || offset >= Math.max(1, size)) { toast(t('hexGotoInvalid'), { tone: 'error' }); return }
    select(offset)
    scroller.current?.focus()
  }

  const rowsView: JSX.Element[] = []
  for (let row = firstRow; row < lastRow; row++) {
    const rowStart = row * HEX_ROW_BYTES
    const hex: JSX.Element[] = []
    const text: JSX.Element[] = []
    for (const column of COLUMNS) {
      const offset = rowStart + column
      if (offset >= size) {
        hex.push(<span key={column} className={css.hexByte}>{'  '}</span>)
        text.push(<span key={column} className={css.hexChar}> </span>)
        continue
      }
      const byte = source.byte(offset)
      const selected = start !== undefined && end !== undefined && offset >= start && offset <= end ? true : undefined
      const cursor = selection?.focus === offset || undefined
      hex.push(<span key={column} className={css.hexByte} data-offset={offset} data-selected={selected} data-cursor={cursor}
        data-zero={byte === 0 || undefined} data-pending={byte === undefined || undefined}>{byte === undefined ? '··' : hexByte(byte)}</span>)
      text.push(<span key={column} className={css.hexChar} data-offset={offset} data-selected={selected} data-cursor={cursor}
        data-pending={byte === undefined || undefined}>{byte === undefined ? '·' : asciiByte(byte)}</span>)
    }
    rowsView.push(
      <div key={row} className={css.hexRow}>
        <span className={css.hexOffset}>{formatOffset(rowStart, size)}</span>
        <span className={css.hexBytes}>{hex}</span>
        <span className={css.hexAscii}>{text}</span>
      </div>,
    )
  }
  const offsetDigits = formatOffset(0, size).length
  const cursorOffset = selection?.focus

  if (text !== undefined) {
    return (
      <div className={css.viewer} data-viewer="hex-text">
        <div className={css.toolbar}>
          <button type="button" className={css.toolButton} onClick={() => { setText(undefined) }}>{t('hexTextBack')}</button>
          <span className={css.separator} />
          <select aria-label={t('hexTextEncoding')} title={t('hexTextEncoding')} value={text.encoding}
            onChange={(event) => { setText({ encoding: event.target.value as TextEncoding }) }}>
            {encodings.map(encoding => <option key={encoding} value={encoding}>{ENCODING_NAMES[encoding]}</option>)}
          </select>
          {size > TEXT_LIMIT && <span>{t('hexTextTruncated', { size: fileSizeText(TEXT_LIMIT), total: fileSizeText(size) })}</span>}
        </div>
        {error !== undefined && <div className={`${css.notice} ${css.error}`} role="alert" title={error.detail}>{t('loadFailed', { error: error.reason })}</div>}
        {text.value === undefined ? <div className={css.message}>{t('loading')}</div>
          : <pre className={css.textView} tabIndex={0} aria-readonly="true">{text.value}</pre>}
      </div>
    )
  }

  const copyActions: readonly ToolAction[] = [
    { id: 'hex-copy-hex', label: t('hexCopyHex'), disabled: selection === undefined, onSelect: () => { void copy('hex') } },
    { id: 'hex-copy-text', label: t('hexCopyText'), disabled: selection === undefined, onSelect: () => { void copy('text') } },
    { id: 'hex-copy-python', label: t('hexCopyPython'), disabled: selection === undefined, onSelect: () => { void copy('python') } },
    { id: 'hex-copy-c', label: t('hexCopyC'), disabled: selection === undefined, onSelect: () => { void copy('c') } },
    { id: 'hex-copy-base64', label: t('hexCopyBase64'), disabled: selection === undefined, onSelect: () => { void copy('base64') } },
  ]

  return (
    <div className={css.viewer} data-viewer="hex">
      <div className={`${css.toolbar} ${css.hexToolbar}`} data-narrow={narrow || undefined}>
        {onBack !== undefined && <><button type="button" className={css.toolButton} onClick={onBack}>{t('hexBack')}</button>{!narrow && <span className={css.separator} />}</>}
        <span className={css.ellipsis} title={t('hexType')}>{signature === undefined ? t('loading') : signature === null ? t('hexUnknownType') : signature.label}</span>
        <span>· {fileSizeText(size)}</span>
        {!narrow && <span className={css.separator} />}
        <input ref={gotoInput} aria-label={t('hexGoto')} placeholder={t('hexGotoPlaceholder')}
          onKeyDown={(event) => { if (event.key === 'Enter' && !isComposingKey(event.nativeEvent)) goto(event.currentTarget.value) }} />
        <button type="button" className={css.toolButton} title={t('hexGoto')} aria-label={t('hexGoto')}
          onClick={() => { if (gotoInput.current !== null) goto(gotoInput.current.value) }}>→</button>
        {!narrow && (
          <select aria-label={t('hexCopy')} value="" disabled={selection === undefined}
            onChange={(event) => { if (event.target.value !== '') void copy(event.target.value as CopyFormat) }}>
            <option value="">{t('hexCopy')}</option>
            <option value="hex">{t('hexCopyHex')}</option>
            <option value="text">{t('hexCopyText')}</option>
            <option value="python">{t('hexCopyPython')}</option>
            <option value="c">{t('hexCopyC')}</option>
            <option value="base64">{t('hexCopyBase64')}</option>
          </select>
        )}
        <select aria-label={t('hexOpenText')} title={t('hexOpenTextTitle')} value=""
          onChange={(event) => { if (event.target.value !== '') setText({ encoding: event.target.value as TextEncoding }) }}>
          <option value="">{t('hexOpenText')}</option>
          {encodings.map(encoding => <option key={encoding} value={encoding}>{ENCODING_NAMES[encoding]}</option>)}
        </select>
        {narrow && <><span className={css.grow} /><ToolActions actions={copyActions} /></>}
      </div>
      {error !== undefined && <div className={`${css.notice} ${css.error}`} role="alert" title={error.detail}>{t('loadFailed', { error: error.reason })}</div>}
      <div className={css.hex}>
        <div ref={bindScroller} className={css.hexScroll} tabIndex={0} role="grid" aria-readonly="true"
          style={{ ['--hex-offset-width' as string]: `${offsetDigits + 2}ch` }}
          onScroll={(event) => { setScrollTop(event.currentTarget.scrollTop) }} onKeyDown={onKeyDown}
          onMouseDown={onMouseDown} onMouseMove={onMouseMove} onMouseUp={() => { dragging.current = false }}>
          {size === 0 ? <div className={css.message}>{fileSizeText(0)}</div> : (
            <div className={css.hexSpacer} style={{ height: spacerHeight }}>
              <div className={css.hexRows} style={{ transform: `translateY(${scaled ? Math.min(spacerHeight - (lastRow - firstRow) * ROW_HEIGHT, scrollTop) : firstRow * ROW_HEIGHT}px)` }}>{rowsView}</div>
            </div>
          )}
        </div>
        <aside className={css.inspector} aria-label={t('hexInspector')}>
          <h3>{t('hexInspector')}</h3>
          {cursorOffset === undefined || start === undefined || end === undefined ? <p>{t('hexNoSelection')}</p> : <>
            <p>{t('hexSelection', { count: end - start + 1, start: start.toString(16).toUpperCase() })}</p>
            <table><tbody>
              <tr><td>{t('hexOffset')}</td><td>0x{start.toString(16).toUpperCase()} ({start})</td></tr>
              {inspected !== undefined && inspectBytes(inspected, littleEndian).map(row => <tr key={row.label}><td>{row.label}</td><td>{row.value}</td></tr>)}
            </tbody></table>
            <p>
              <button type="button" className={css.toolButton} aria-pressed={littleEndian} onClick={() => { setLittleEndian(true) }}>{t('hexLittle')}</button>
              <button type="button" className={css.toolButton} aria-pressed={!littleEndian} onClick={() => { setLittleEndian(false) }}>{t('hexBig')}</button>
            </p>
          </>}
        </aside>
      </div>
    </div>
  )
}
