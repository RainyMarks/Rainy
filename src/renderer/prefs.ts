/** Interface preferences stored by the Host, with theme, color scheme, accent, fonts and font sizes applied to the page. */
import { useSyncExternalStore } from 'react'
import { effectiveAccent, fontListPrefix, normalizeAccent, normalizeColorScheme } from '../shared/appearance.ts'
import type { UiPreferences } from '../shared/rpc.ts'
import { host } from './rpc.ts'

/** Defaults until the Host answers; they match the Host's own defaults. */
const DEFAULT_PREFS: UiPreferences = {
  locale: 'zh', theme: 'system', uiFontSize: 14, codeFontSize: 13, busyEnter: 'queue', stepDetail: 'standard', showUsage: true, liveDetails: true,
  colorScheme: 'graphite', accent: 'auto', uiFont: '', codeFont: '', inlineCompletion: false, completionModel: '', autoKeepChanges: true,
  rainEffects: true, optics: false, webSearch: true, markdownFocus: false, markdownTypewriter: false, markdownImages: 'assets', contextStrategy: 'recall',
  notify: true,
}

let current: UiPreferences = DEFAULT_PREFS
/** Whether `current` holds the user's preferences rather than the defaults shown before the Host answered. */
let known = false
const listeners = new Set<() => void>()
const darkQuery = typeof window === 'undefined' ? undefined : window.matchMedia('(prefers-color-scheme: dark)')

function apply(prefs: UiPreferences): void {
  if (typeof document === 'undefined') return
  const dark = prefs.theme === 'dark' || (prefs.theme === 'system' && darkQuery?.matches === true)
  document.body.toggleAttribute('data-rainy-dark', dark)
  document.documentElement.lang = prefs.locale === 'zh' ? 'zh-CN' : 'en'
  const scheme = normalizeColorScheme(prefs.colorScheme)
  const accent = normalizeAccent(prefs.accent)
  document.body.setAttribute('data-color-scheme', scheme)
  document.body.setAttribute('data-accent', effectiveAccent(scheme, accent))
  const style = document.documentElement.style
  style.setProperty('--rainy-content-font-size', `${prefs.uiFontSize}px`)
  style.setProperty('--rainy-code-font-size', `${prefs.codeFontSize}px`)
  // The font stacks in `theme/base.css` start with these lists; each name ends with a comma.
  for (const [name, value] of [['--rainy-ui-font', prefs.uiFont], ['--rainy-code-font', prefs.codeFont]] as const) {
    const prefix = fontListPrefix(value)
    if (prefix === '') style.removeProperty(name)
    else style.setProperty(name, prefix)
  }
  // The desktop themes native menus and dialogs from this attribute, and takes the page language as the user's only
  // while it is present (`src/preload/preload-chrome.ts`), so the defaults never reach it.
  if (known) document.documentElement.setAttribute('data-rainy-theme-source', prefs.theme)
}

function publish(prefs: UiPreferences): void {
  // Defaults fill fields a Host of another version leaves out; normalize legacy scheme/accent values (e.g. "neutral").
  current = {
    ...DEFAULT_PREFS,
    ...prefs,
    colorScheme: normalizeColorScheme(prefs.colorScheme),
    accent: normalizeAccent(prefs.accent),
  }
  known = true
  apply(current)
  for (const listener of listeners) listener()
}

if (typeof window !== 'undefined') {
  apply(current)
  darkQuery?.addEventListener('change', () => {
    apply(current)
    if (current.theme === 'system') {
      // Refresh snapshot identity so useSyncExternalStore consumers re-render on system theme flips.
      current = { ...current }
      for (const listener of listeners) listener()
    }
  })
  const fetchPrefs = (): void => { void host.call('prefs.get').then(publish, () => undefined) }
  host.on('prefs.changed', publish)
  host.onState(() => { if (host.state === 'open') fetchPrefs() })
  if (host.state === 'open') fetchPrefs()
}

/** @returns The current preferences; re-renders when they change. */
export function usePrefs(): UiPreferences {
  return useSyncExternalStore(listener => { listeners.add(listener); return () => { listeners.delete(listener) } }, () => current)
}

/** @returns The current preferences without subscribing. */
export function getPrefs(): UiPreferences {
  return current
}

/** @returns Whether the page currently uses the dark palette. */
export function isDark(): boolean {
  return typeof document !== 'undefined' && document.body.hasAttribute('data-rainy-dark')
}
