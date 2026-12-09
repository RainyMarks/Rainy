// @vitest-environment happy-dom
/** Component tests for HexViewer narrow-pane toolbar folding and ProjectMap adaptive 3+ digit change badges. */
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { HexViewer } from '../../src/renderer/ide/viewers/HexViewer.tsx'
import { host } from './ide-host-mock.ts'

vi.mock('../../src/renderer/rpc.ts', () => import('./ide-host-mock.ts'))
;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const roots: Root[] = []
function mount(element: JSX.Element): HTMLElement {
  const container = document.createElement('div')
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => { root.render(element) })
  return container
}

async function flush(ms = 30): Promise<void> {
  await act(async () => { await new Promise(resolve => setTimeout(resolve, ms)) })
}

function mockNarrowMatchMedia(narrow: boolean): void {
  vi.spyOn(window, 'matchMedia').mockImplementation((query: string) => ({
    matches: query.includes('max-width') ? narrow : false,
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false,
  }) as MediaQueryList)
}

afterEach(() => {
  for (const root of roots.splice(0)) act(() => { root.unmount() })
  document.body.replaceChildren()
  host.call.mockReset()
  vi.restoreAllMocks()
})

describe('HexViewer narrow-pane toolbar', () => {
  const stubFetch = (): void => {
    const payload = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01, 0x02, 0x03])
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response(payload, { status: 206, headers: { etag: '"v1"' } }))
  }

  it('shows inline copy select on wide panes and folds copy actions into the More menu on narrow panes', async () => {
    stubFetch()
    mockNarrowMatchMedia(false)
    const wide = mount(<HexViewer url="/rainy/ide/raw?w=w&p=a.bin" size={12} onChanged={() => undefined} />)
    await flush()
    expect(wide.querySelector('[data-narrow]')).toBeNull()
    expect(wide.querySelector('[data-tool-more]')).toBeNull()
    expect(wide.querySelectorAll('select')).toHaveLength(2)

    mockNarrowMatchMedia(true)
    const narrow = mount(<HexViewer url="/rainy/ide/raw?w=w&p=a.bin" size={12} onChanged={() => undefined} />)
    await flush()
    expect(narrow.querySelector('[data-narrow]')).not.toBeNull()
    // Copy select moved into ToolActions ("More") menu; only the encoding select remains inline.
    expect(narrow.querySelectorAll('select')).toHaveLength(1)
    const more = narrow.querySelector<HTMLButtonElement>('[data-tool-more]')
    expect(more).not.toBeNull()
    act(() => { more!.click() })
    const items = [...document.body.querySelectorAll('[role="menuitem"]')]
    expect(items).toHaveLength(5)
  })
})
