import { act, render, screen, waitFor } from "@testing-library/react"
import { useFormatter, useTranslations } from "next-intl"
import { renderToString } from "react-dom/server"
import { afterEach, describe, expect, it, vi } from "vitest"

import * as messages from "@/i18n/messages"
import enMessages from "@/i18n/messages/en.json"
import zhCnMessages from "@/i18n/messages/zh-CN.json"
import zhTwMessages from "@/i18n/messages/zh-TW.json"
import arMessages from "@/i18n/messages/ar.json"
import type { SystemLanguageSettings } from "@/lib/types"

const api = vi.hoisted(() => ({
  getSystemLanguageSettings: vi.fn<() => Promise<SystemLanguageSettings>>(),
}))
vi.mock("@/lib/api", () => api)

import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { AppI18nProvider } from "./i18n-provider"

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
  const promise = new Promise<T>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

describe("AppI18nProvider", () => {
  afterEach(() => {
    document.documentElement.lang = ""
    document.documentElement.dir = ""
    window.localStorage.clear()
    vi.restoreAllMocks()
  })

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
