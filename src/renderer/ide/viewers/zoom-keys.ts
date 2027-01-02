/** Pointer gestures for document zoom in WebView2. */
import { useEffect, useRef } from 'react'

type Zoom = (direction: 1 | -1, clientX: number, clientY: number) => void

export function useWheelZoom(stage: HTMLElement | null, zoom: Zoom, enabled = true): void {
  const latest = useRef(zoom)
  latest.current = zoom
  useEffect(() => {
    if (!enabled || stage === null) return
    // Touchpads report pinch as modified wheel events. React's passive wheel listeners cannot cancel scrolling.
    const onWheel = (event: WheelEvent): void => {
      if (!(event.ctrlKey || event.metaKey) || event.deltaY === 0) return
      event.preventDefault()
      latest.current(event.deltaY < 0 ? 1 : -1, event.clientX, event.clientY)
    }
    stage.addEventListener('wheel', onWheel, { passive: false })
    return () => { stage.removeEventListener('wheel', onWheel) }
  }, [stage, enabled])
}
