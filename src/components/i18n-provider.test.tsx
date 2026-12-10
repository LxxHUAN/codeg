import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import type { EventCallback } from "@tauri-apps/api/event"
import {
  useFormatter,
  useLocale,
  useTranslations,
  type AbstractIntlMessages,
} from "next-intl"
import { startTransition, useEffect, useLayoutEffect } from "react"
import { renderToString } from "react-dom/server"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { MockInstance } from "vitest"

import * as messages from "@/i18n/messages"
import enMessages from "@/i18n/messages/en.json"
import zhCnMessages from "@/i18n/messages/zh-CN.json"
import zhTwMessages from "@/i18n/messages/zh-TW.json"
import arMessages from "@/i18n/messages/ar.json"
import {
  LANGUAGE_COOKIE_KEY,
  LANGUAGE_SETTINGS_STORAGE_KEY as STORAGE_KEY,
} from "@/lib/i18n"
import type { AppLocale, SystemLanguageSettings } from "@/lib/types"

const api = vi.hoisted(() => ({
  getSystemLanguageSettings: vi.fn<() => Promise<SystemLanguageSettings>>(),
}))
vi.mock("@/lib/api", () => api)

import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { AppI18nProvider, useAppI18n } from "./i18n-provider"

function LocalizedContent() {
  const t = useTranslations("Folder.sidebar")
  const format = useFormatter()
  const localTime = format.dateTime(new Date("2026-11-30T12:00:00Z"), {
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  })
  return (
    <Tabs defaultValue="one">
      <TabsList>
        <TabsTrigger value="one">{t("newChat")}</TabsTrigger>
      </TabsList>
      <TabsContent value="one">
        <output data-testid="local-time">{localTime}</output>
      </TabsContent>
    </Tabs>
  )
}

function App() {
  return (
    <AppI18nProvider>
      <LocalizedContent />
    </AppI18nProvider>
  )
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

describe("AppI18nProvider", () => {
  it.each([
    ["en", "en", "ltr", enMessages.Folder.sidebar.newChat],
    ["zh_cn", "zh-CN", "ltr", zhCnMessages.Folder.sidebar.newChat],
    ["zh_tw", "zh-TW", "ltr", zhTwMessages.Folder.sidebar.newChat],
    ["ar", "ar", "rtl", arMessages.Folder.sidebar.newChat],
  ] as const)(
    "uses %s messages and the document and Radix direction",
    async (language, lang, dir, label) => {
      api.getSystemLanguageSettings.mockResolvedValue({
        mode: "manual",
        language,
      })
      render(<App />)
      const tab = await screen.findByRole("tab", { name: label })
      expect(tab.closest('[data-slot="tabs"]')).toHaveAttribute("dir", dir)
      expect(document.documentElement.lang).toBe(lang)
      expect(document.documentElement.dir).toBe(dir)
    }
  )

  it("keeps the boot screen through settings and non-English message loading", async () => {
    const settings = deferred<SystemLanguageSettings>()
    const dictionary = deferred<typeof zhCnMessages>()
    api.getSystemLanguageSettings.mockReturnValue(settings.promise)
    const load = vi
      .spyOn(messages, "getMessagesForLocale")
      .mockReturnValue(dictionary.promise)
    render(<App />)

    expect(screen.getByText("codeg")).toBeVisible()
    expect(screen.queryByRole("tab")).toBeNull()

    await act(async () =>
      settings.resolve({ mode: "manual", language: "zh_cn" })
    )
    expect(load).toHaveBeenCalledWith("zh_cn")
    expect(screen.getByText("codeg")).toBeVisible()
    expect(screen.queryByRole("tab")).toBeNull()
    expect(screen.queryByTestId("local-time")).toBeNull()

    await act(async () => dictionary.resolve(zhCnMessages))
    expect(
      screen.getByRole("tab", { name: zhCnMessages.Folder.sidebar.newChat })
    ).toBeVisible()
    expect(screen.queryByText("codeg")).toBeNull()
  })

  it("hydrates the same boot screen and formats in the client's time zone", async () => {
    api.getSystemLanguageSettings.mockResolvedValue({
      mode: "manual",
      language: "en",
    })
    const readOptions = Intl.DateTimeFormat.prototype.resolvedOptions
    let timeZone = "Asia/Tokyo"
    vi.spyOn(
      Intl.DateTimeFormat.prototype,
      "resolvedOptions"
    ).mockImplementation(function (this: Intl.DateTimeFormat) {
      return { ...readOptions.call(this), timeZone }
    })
    const container = document.createElement("div")
    document.body.append(container)
    const recover = vi.fn()
    container.innerHTML = renderToString(<App />)
    expect(container).toHaveTextContent("codeg")
    expect(container).not.toHaveTextContent(enMessages.Folder.sidebar.newChat)
    render(<App />, { container, hydrate: true, onRecoverableError: recover })

    expect(await screen.findByTestId("local-time")).toHaveTextContent("21:00")
    expect(recover).not.toHaveBeenCalled()

    timeZone = "America/New_York"
    act(() => window.dispatchEvent(new Event("focus")))
    expect(screen.getByTestId("local-time")).toHaveTextContent("07:00")

    const visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockReturnValue("hidden")
    timeZone = "Europe/Paris"
    act(() => document.dispatchEvent(new Event("visibilitychange")))
    expect(screen.getByTestId("local-time")).toHaveTextContent("07:00")
    visibility.mockReturnValue("visible")
    act(() => document.dispatchEvent(new Event("visibilitychange")))
    await waitFor(() =>
      expect(screen.getByTestId("local-time")).toHaveTextContent("13:00")
    )
  })
})

const dictionaries = { en: enMessages, ar: arMessages, zh_cn: zhCnMessages }
type TestLocale = keyof typeof dictionaries
const manual = (language: AppLocale) => ({ mode: "manual" as const, language })
type Handler = EventCallback<SystemLanguageSettings>
const handlers: Handler[] = []
const listen = vi.fn<() => Promise<number>>()
const unlisten = vi.fn()
let load: MockInstance<typeof messages.getMessagesForLocale>
function chunk() {
  const pending = deferred<AbstractIntlMessages>()
  load.mockReturnValueOnce(pending.promise)
  return pending
}
const error = new Error("chunk unavailable")
const flush = (change: () => void) => act(async () => change())

// Let a local settings save finish during GET while keeping the real boot UI.
vi.mock("@/components/layout/app-boot-loading", async (load) => {
  const { AppBootLoading } =
    await load<typeof import("@/components/layout/app-boot-loading")>()
  return {
    AppBootLoading: function BootWithSettings() {
      useSettingsProbe()
      return <AppBootLoading />
    },
  }
})

function emit(payload: SystemLanguageSettings, handler = handlers[0]) {
  handler({ event: "app://language-settings-updated", id: 1, payload })
}

function storage(newValue: string, storageArea = localStorage) {
  window.dispatchEvent(
    new StorageEvent("storage", { key: STORAGE_KEY, newValue, storageArea })
  )
}

function snapshot() {
  const tab = screen.queryByRole("tab")
  const { lang, dir } = document.documentElement
  const tabs = tab?.closest<HTMLElement>('[data-slot="tabs"]')
  return [tab?.textContent, tabs?.dir, lang, dir]
}

function expected(locale: TestLocale) {
  const dir = locale === "ar" ? "rtl" : "ltr"
  const label = dictionaries[locale].Folder.sidebar.newChat
  return [label, dir, locale === "zh_cn" ? "zh-CN" : locale, dir]
}

let context: ReturnType<typeof useAppI18n>
let committed: ReturnType<typeof snapshot>
const mounts: string[] = []
let onLayout: ((target: AppLocale) => void) | undefined
let onPassiveCleanup: (() => void) | undefined

function useSettingsProbe() {
  const current = useAppI18n()
  const locale = useLocale()
  useLayoutEffect(() => {
    context = current
    committed = snapshot()
    onLayout?.(current.appLocale)
  }, [current, locale])
  useEffect(() => () => onPassiveCleanup?.(), [current.appLocale])
}

function DraftPage() {
  useSettingsProbe()
  useEffect(() => {
    mounts.push("mounted")
    return () => {
      mounts.push("unmounted")
    }
  }, [])
  return (
    <>
      <LocalizedContent />
      <input aria-label="Draft" />
    </>
  )
}

const draftPage = (
  <AppI18nProvider>
    <DraftPage />
  </AppI18nProvider>
)

async function boot(settings: SystemLanguageSettings = manual("en")) {
  api.getSystemLanguageSettings.mockResolvedValue(settings)
  render(draftPage)
  await screen.findByRole("tab")
  const input = screen.getByRole("textbox")
  fireEvent.change(input, { target: { value: "unsent draft" } })
  input.focus()
  return input
}

function check(input: HTMLElement, locale: TestLocale) {
  expect(snapshot()).toEqual(expected(locale))
  expect(committed).toEqual(expected(locale))
  expect(screen.getByRole("textbox")).toBe(input)
  expect(input).toHaveValue("unsent draft")
  expect(input).toHaveFocus()
  expect(mounts).toEqual(["mounted"])
}

const choose = (locale: TestLocale) =>
  flush(() => context.setLanguageSettings(manual(locale)))

function retry(locale: TestLocale) {
  const { appLanguage, retry } = dictionaries[locale].SystemSettings
  return screen.queryByRole("button", { name: appLanguage + " " + retry })
}

beforeEach(() => {
  mounts.length = 0
  load = vi.spyOn(messages, "getMessagesForLocale")
  vi.spyOn(console, "error").mockImplementation(() => {})
  handlers.length = 0
  listen.mockReset().mockResolvedValue(1)
  unlisten.mockClear()
  vi.stubGlobal("__TAURI_INTERNALS__", {
    transformCallback: (handler: Handler) => handlers.push(handler),
    invoke: async (command: string) => {
      if (command === "plugin:event|listen") return listen()
      if (command === "plugin:event|unlisten") unlisten()
    },
  })
})

afterEach(() => {
  onLayout = undefined
  onPassiveCleanup = undefined
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
  localStorage.clear()
  document.documentElement.lang = ""
  document.documentElement.dir = ""
})

it("C3 disposes late StrictMode listeners and disables old handlers", async () => {
  const registration = deferred<number>()
  listen.mockReturnValue(registration.promise)
  api.getSystemLanguageSettings.mockResolvedValue(manual("en"))
  const view = render(<App />, { reactStrictMode: true })
  expect(listen).not.toHaveBeenCalled()
  await waitFor(() => expect(listen).toHaveBeenCalled())
  view.unmount()
  const writes = vi.spyOn(Storage.prototype, "setItem")
  for (const handler of handlers) emit(manual("ar"), handler)
  await flush(() => registration.resolve(1))
  expect(unlisten).toHaveBeenCalledTimes(handlers.length)
  expect(writes).not.toHaveBeenCalled()
})

it("C4 reuses a successful dictionary on revisiting its language", async () => {
  const first = await messages.getMessagesForLocale("ar")
  await boot(manual("ar"))
  expect(await load.mock.results[1].value).toBe(first)
})

const startups = [
  ["C2 GET rejection", "en", null],
  ["R1 Arabic chunk rejection", "en", "ar"],
  ["R1 Chinese chunk rejection", "en", "zh_cn"],
  ["R10 Arabic SSR hint", "ar", "en"],
] as const

it.each(startups)("%s boots in English", async (_, hint, target) => {
  const get = deferred<SystemLanguageSettings>()
  api.getSystemLanguageSettings.mockReturnValue(get.promise)
  const container = document.body.appendChild(document.createElement("div"))
  const app = (
    <AppI18nProvider initialLocale={hint}>
      <DraftPage />
    </AppI18nProvider>
  )
  container.innerHTML = renderToString(app)
  render(app, { container, hydrate: true })
  expect(screen.getByText("codeg")).toBeVisible()
  expect(load).not.toHaveBeenCalled()
  const failing = target && target !== "en" ? chunk() : null
  await flush(() => (target ? get.resolve(manual(target)) : get.reject(error)))
  if (failing && target) {
    expect(load).toHaveBeenCalledWith(target)
    await flush(() => failing.reject(error))
    expect(retry("en")).not.toBeNull()
    expect(context.languageSettings).toEqual(manual(target))
  } else {
    expect(load).not.toHaveBeenCalled()
  }
  expect(snapshot()).toEqual(expected("en"))
})

const switches = [
  ["R2/R6", "en", "ar"],
  ["R3", "zh_cn", "ar"],
  ["R3", "ar", "zh_cn"],
] as const

it.each(switches)("%s retains the draft from %s to %s", async (_, from, to) => {
  const input = await boot(manual(from))
  load.mockClear()
  const pending = chunk()
  await choose(to)
  check(input, from)
  if (from === "en") {
    await flush(() => pending.resolve(arMessages))
    check(input, "ar")
    await choose("en")
    expect(load.mock.calls).toEqual([["ar"]])
    check(input, "en")
    return
  }
  await flush(() => pending.reject(error))
  check(input, from)
  const button = retry(from)
  expect(button).toBeVisible()
  if (from === "ar") {
    const next = chunk()
    await flush(() => button!.click())
    await flush(() => next.resolve(zhCnMessages))
    check(input, to)
  }
})

it("R4 merges echoes and retries the failed language only on click", async () => {
  const input = await boot()
  const settings = manual("ar")
  const first = chunk()
  await choose("ar")
  await flush(() => first.reject(error))
  await waitFor(() => expect(listen).toHaveBeenCalled())
  const writes = vi.spyOn(Storage.prototype, "setItem")
  const cookies = vi.spyOn(Document.prototype, "cookie", "set")
  const save = deferred<SystemLanguageSettings>()
  void save.promise.then(context.setLanguageSettings)
  await flush(() => save.resolve(settings))
  await flush(() => emit(settings))
  await flush(() => storage(JSON.stringify(settings)))
  expect(load.mock.calls).toEqual([["ar"]])
  const button = retry("en")
  expect(button).not.toBeNull()

  const next = chunk()
  await flush(() => {
    button!.click()
    button!.click()
  })
  expect(load.mock.calls).toEqual([["ar"], ["ar"]])
  expect(button).not.toBeInTheDocument()
  await flush(() => next.resolve(arMessages))
  check(input, "ar")
  expect(retry("ar")).toBeNull()
  expect(context.languageSettings).toEqual(settings)
  expect(writes).not.toHaveBeenCalled()
  expect(cookies).not.toHaveBeenCalled()
})

const races = [
  ["zh_cn", "resolve"],
  ["zh_cn", "reject"],
  ["zh_cn", "reject at commit"],
  ["en", "resolve"],
] as const

it.each(races)(
  "R5/R6 keeps %s when obsolete Arabic can %s",
  async (to, outcome) => {
    const observed = deferred<boolean>()
    let cleaned = false
    const atCommit = outcome === "reject at commit"
    const input = await boot()
    const slow = chunk()
    const fast = to === "zh_cn" ? chunk() : null
    await choose("ar")
    if (atCommit) {
      const now = performance.now.bind(performance)
      let offset = 0
      onLayout = (target) => {
        if (target !== to) return
        // Exhaust the scheduler slice so the passive cleanup yields.
        offset = 20
        slow.reject(error)
        void slow.promise.catch(() => {}).then(() => observed.resolve(cleaned))
      }
      onPassiveCleanup = () => {
        cleaned = true
      }
      vi.spyOn(performance, "now").mockImplementation(() => now() + offset)
      vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", false)
      startTransition(() => context.setLanguageSettings(manual(to)))
      expect(await observed.promise).toBe(false)
      await waitFor(() => expect(cleaned).toBe(true))
    } else {
      await choose(to)
    }
    if (fast) await flush(() => fast.resolve(zhCnMessages))
    expect(snapshot()).toEqual(expected(to))
    if (!atCommit) {
      await flush(() =>
        outcome === "resolve" ? slow.resolve(arMessages) : slow.reject(error)
      )
    }
    expect(load.mock.calls).toEqual(to === "en" ? [["ar"]] : [["ar"], [to]])
    expect(console.error).not.toHaveBeenCalled()
    expect(retry(to)).toBeNull()
    check(input, to)
  }
)

it.each(["storage", "Tauri", "save"])(
  "R7 keeps newer %s settings",
  async (source) => {
    const get = deferred<SystemLanguageSettings>()
    const target = source === "storage" ? "zh_cn" : "en"
    const wanted = manual(target)
    const value = JSON.stringify(wanted)
    api.getSystemLanguageSettings.mockReturnValue(get.promise)
    render(draftPage)
    await waitFor(() => expect(listen).toHaveBeenCalled())
    await flush(() => {
      if (source === "Tauri") emit(wanted)
      else if (source === "save") context.setLanguageSettings(wanted)
      else {
        localStorage.setItem(STORAGE_KEY, value)
        storage(value)
      }
    })
    const writes = vi.spyOn(Storage.prototype, "setItem")
    const cookies = vi.spyOn(Document.prototype, "cookie", "set")
    await flush(() => get.resolve(manual("ar")))
    await screen.findByRole("tab")
    expect(context.languageSettings).toEqual(wanted)
    expect(writes).not.toHaveBeenCalled()
    expect(cookies).not.toHaveBeenCalled()
    expect(localStorage.getItem(STORAGE_KEY)).toBe(value)
    expect(document.cookie).toContain(
      LANGUAGE_COOKIE_KEY + "=" + expected(target)[2]
    )
  }
)

it("R8 consumes only the live localStorage snapshot", async () => {
  const input = await boot()
  const live = JSON.stringify(manual("zh_cn"))
  localStorage.setItem(STORAGE_KEY, live)
  await flush(() => storage(JSON.stringify(manual("ar"))))
  await flush(() => storage(live, sessionStorage))
  expect(load).not.toHaveBeenCalled()
  expect(context.languageSettings).toEqual(manual("en"))
  const writes = vi.spyOn(Storage.prototype, "setItem")
  await flush(() => storage(live))
  await waitFor(() => check(input, "zh_cn"))
  expect(writes).not.toHaveBeenCalled()
})

it("R9 preserves the page and revokes chunks on languagechange", async () => {
  let language = "en"
  vi.spyOn(navigator, "languages", "get").mockImplementation(() => [language])
  const input = await boot({ mode: "system", language: "en" })
  const first = chunk()
  const late = chunk()
  const change = (locale: string) =>
    flush(() => {
      language = locale
      window.dispatchEvent(new Event("languagechange"))
    })
  await change("ar")
  check(input, "en")
  await flush(() => first.reject(error))
  check(input, "en")
  expect(retry("en")).not.toBeNull()
  await change("en")
  await change("ar")
  await change("en")
  vi.mocked(console.error).mockClear()
  await flush(() => late.reject(error))
  expect(console.error).not.toHaveBeenCalled()
  expect(load.mock.calls).toEqual([["ar"], ["ar"]])
  expect(retry("en")).toBeNull()
  check(input, "en")
})
