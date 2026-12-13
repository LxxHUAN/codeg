"use client"

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import {
  NextIntlClientProvider,
  useTranslations,
  type AbstractIntlMessages,
} from "next-intl"
import { Direction } from "radix-ui"
import { getFallbackMessages, getMessagesForLocale } from "@/i18n/messages"
import {
  fromIntlLocale,
  getSystemLocaleCandidates,
  isAppLocale,
  LANGUAGE_COOKIE_KEY,
  LANGUAGE_MODE_COOKIE_KEY,
  LANGUAGE_SETTINGS_STORAGE_KEY,
  normalizeLanguageSettings,
  resolveAppLocale,
  toIntlLocale,
  type IntlLocale,
} from "@/lib/i18n"
import { getSystemLanguageSettings } from "@/lib/api"
import { disposeTauriListener } from "@/lib/tauri-listener"
import { AppBootLoading } from "@/components/layout/app-boot-loading"
import type { AppLocale, SystemLanguageSettings } from "@/lib/types"

interface AppI18nContextValue {
  appLocale: AppLocale
  languageSettings: SystemLanguageSettings
  languageSettingsLoaded: boolean
  setLanguageSettings: (settings: SystemLanguageSettings) => void
}

const AppI18nContext = createContext<AppI18nContextValue | null>(null)
const LANGUAGE_SETTINGS_UPDATED_EVENT = "app://language-settings-updated"

interface LocaleAttempt {
  locale: AppLocale
  attemptId: number
  messages?: AbstractIntlMessages | null
}

const englishBundle = {
  locale: "en" as AppLocale,
  messages: getFallbackMessages(),
}

function subscribeSystemLocale(onStoreChange: () => void) {
  if (typeof window === "undefined") return () => {}

  window.addEventListener("languagechange", onStoreChange)
  return () => {
    window.removeEventListener("languagechange", onStoreChange)
  }
}

function getSystemLocaleSnapshot(): string {
  return getSystemLocaleCandidates().join("|")
}

function getSystemLocaleServerSnapshot(): string {
  return ""
}

let clientTimeZone: string | undefined

function readClientTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"
}

function getTimeZoneSnapshot(): string {
  return (clientTimeZone ??= readClientTimeZone())
}

// Use the same snapshot during export and hydration. The boot screen stays
// visible while the provider picks up the client's preferences.
function getTimeZoneServerSnapshot(): string {
  return "UTC"
}

function subscribeTimeZone(onStoreChange: () => void) {
  const refresh = () => {
    clientTimeZone = readClientTimeZone()
    onStoreChange()
  }
  const onVisibilityChange = () => {
    if (document.visibilityState === "visible") refresh()
  }
  window.addEventListener("focus", refresh)
  document.addEventListener("visibilitychange", onVisibilityChange)
  refresh()
  return () => {
    window.removeEventListener("focus", refresh)
    document.removeEventListener("visibilitychange", onVisibilityChange)
  }
}

function persistLanguageSettings(settings: SystemLanguageSettings) {
  if (typeof window === "undefined") return

  try {
    const value = JSON.stringify(settings)
    if (window.localStorage.getItem(LANGUAGE_SETTINGS_STORAGE_KEY) !== value) {
      window.localStorage.setItem(LANGUAGE_SETTINGS_STORAGE_KEY, value)
    }
  } catch {
    // Ignore write failures (e.g. disabled storage).
  }
}

function persistLanguageCookies(
  settings: SystemLanguageSettings,
  appLocale: AppLocale
) {
  if (typeof document === "undefined") return

  const maxAge = 60 * 60 * 24 * 365
  document.cookie = `${LANGUAGE_MODE_COOKIE_KEY}=${settings.mode}; Path=/; Max-Age=${maxAge}; SameSite=Lax`
  document.cookie = `${LANGUAGE_COOKIE_KEY}=${toIntlLocale(appLocale)}; Path=/; Max-Age=${maxAge}; SameSite=Lax`
}

export function useAppI18n() {
  const context = useContext(AppI18nContext)
  if (!context) {
    throw new Error("useAppI18n must be used within AppI18nProvider")
  }
  return context
}

const localeDirection = (locale: AppLocale) => (locale === "ar" ? "rtl" : "ltr")

function DocumentLocale({ locale }: { locale: AppLocale }) {
  useLayoutEffect(() => {
    document.documentElement.lang = toIntlLocale(locale)
    document.documentElement.dir = localeDirection(locale)
  }, [locale])
  return null
}

function LanguageRetry({ onRetry }: { onRetry: () => void }) {
  const t = useTranslations("SystemSettings")
  const label = t("appLanguage")
  const retry = t("retry")
  return (
    <div className="pointer-events-none fixed end-3 bottom-[calc(env(safe-area-inset-bottom)+2.5rem)] z-40 flex max-w-[calc(100%-1.5rem)] flex-wrap items-center gap-2 rounded-md border bg-background px-3 py-2 text-sm text-foreground shadow-md [&>button]:pointer-events-auto [&>button]:underline">
      <span role="status">{label}</span>
      <button type="button" aria-label={`${label} ${retry}`} onClick={onRetry}>
        {retry}
      </button>
    </div>
  )
}

interface AppI18nProviderProps {
  children: React.ReactNode
  initialLocale?: IntlLocale
}

export function AppI18nProvider({
  children,
  initialLocale = "en",
}: AppI18nProviderProps) {
  const initialAppLocale = fromIntlLocale(initialLocale)
  const [languageSettings, setLanguageSettingsState] =
    useState<SystemLanguageSettings>({
      mode: "manual",
      language: initialAppLocale,
    })
  const settingsEpoch = useRef(0)
  const [hasAcceptedSettings, setHasAcceptedSettings] = useState(false)
  const [languageSettingsLoaded, setLanguageSettingsLoaded] = useState(false)
  const [appliedBundle, setAppliedBundle] = useState(englishBundle)
  const [hasBooted, setHasBooted] = useState(false)
  const [attempt, setAttempt] = useState<LocaleAttempt>({
    locale: "en",
    attemptId: 0,
  })

  const timeZone = useSyncExternalStore(
    subscribeTimeZone,
    getTimeZoneSnapshot,
    getTimeZoneServerSnapshot
  )

  const systemLocaleSnapshot = useSyncExternalStore(
    subscribeSystemLocale,
    getSystemLocaleSnapshot,
    getSystemLocaleServerSnapshot
  )
  const systemLocaleCandidates = useMemo(
    () => (systemLocaleSnapshot ? systemLocaleSnapshot.split("|") : []),
    [systemLocaleSnapshot]
  )

  const setLanguageSettings = useCallback(
    (settings: SystemLanguageSettings, persist = true) => {
      const normalized = normalizeLanguageSettings(settings)
      settingsEpoch.current += 1
      setLanguageSettingsState((current) =>
        current.mode === normalized.mode &&
        current.language === normalized.language
          ? current
          : normalized
      )
      setHasAcceptedSettings(true)
      if (persist) persistLanguageSettings(normalized)
    },
    []
  )

  useLayoutEffect(() => {
    if (typeof window === "undefined") return

    const onStorage = (event: StorageEvent) => {
      if (event.key !== LANGUAGE_SETTINGS_STORAGE_KEY || !event.newValue) return

      try {
        const storage = window.localStorage
        if (
          event.storageArea !== storage ||
          storage.getItem(LANGUAGE_SETTINGS_STORAGE_KEY) !== event.newValue
        )
          return
        const next = JSON.parse(event.newValue) as SystemLanguageSettings | null
        if (
          (next?.mode === "system" || next?.mode === "manual") &&
          isAppLocale(next.language)
        )
          setLanguageSettings(next, false)
      } catch {
        // Ignore malformed storage payloads.
      }
    }

    window.addEventListener("storage", onStorage)

    let unlisten: (() => void) | null = null
    let cancelled = false

    void import("@tauri-apps/api/event")
      .then(({ listen }) => {
        if (cancelled) return
        return listen<SystemLanguageSettings>(
          LANGUAGE_SETTINGS_UPDATED_EVENT,
          (event) => {
            if (cancelled) return
            setLanguageSettings(event.payload)
          }
        )
      })
      .then((dispose) => {
        if (!dispose) return
        if (cancelled) {
          disposeTauriListener(dispose, "I18nProvider.languageSettings")
          return
        }
        unlisten = dispose
      })
      .catch(() => {
        // Ignore when running in non-tauri environment.
      })

    return () => {
      cancelled = true
      window.removeEventListener("storage", onStorage)
      disposeTauriListener(unlisten, "I18nProvider.languageSettings")
    }
  }, [setLanguageSettings])

  useLayoutEffect(() => {
    let cancelled = false
    const epoch = settingsEpoch.current

    getSystemLanguageSettings()
      .then((settings) => {
        if (cancelled || settingsEpoch.current !== epoch) return
        setLanguageSettings(settings)
      })
      .catch((err) => {
        if (!cancelled && settingsEpoch.current === epoch)
          console.error("[i18n] load language settings failed:", err)
      })
      .finally(() => {
        if (!cancelled) {
          setLanguageSettingsLoaded(true)
        }
      })

    return () => {
      cancelled = true
    }
  }, [setLanguageSettings])

  const appLocale = useMemo(
    () => resolveAppLocale(languageSettings, systemLocaleCandidates),
    [languageSettings, systemLocaleCandidates]
  )

  const canPersistCookies = languageSettingsLoaded || hasAcceptedSettings
  useEffect(() => {
    if (!canPersistCookies) return
    persistLanguageCookies(languageSettings, appLocale)
  }, [appLocale, languageSettings, canPersistCookies])

  // Push the resolved locale to the system tray menu (Tauri only). The
  // tray was built once at app startup with whatever was persisted then,
  // so without this it would stay stale after a language change.
  useEffect(() => {
    if (typeof window === "undefined") return
    if (!("__TAURI_INTERNALS__" in window)) return
    void import("@/lib/tauri")
      .then((t) => t.setTrayLocale(appLocale))
      .catch(() => {
        // Tray refresh is best-effort: the tray may not be installed
        // (Linux without a status-bar host), and a stale label is a
        // smaller problem than crashing the i18n provider.
      })
  }, [appLocale])

  const { locale, attemptId, messages: loadedMessages } = attempt
  const failedAttempt = locale === appLocale && loadedMessages === null
  if (languageSettingsLoaded && locale !== appLocale) {
    setAttempt({ locale: appLocale, attemptId: attemptId + 1 })
    if (appLocale === "en") setAppliedBundle(englishBundle)
  } else if (loadedMessages && appliedBundle.locale !== locale) {
    setAppliedBundle({ locale, messages: loadedMessages })
  } else if (
    !hasBooted &&
    languageSettingsLoaded &&
    (appliedBundle.locale === appLocale || failedAttempt)
  ) {
    setHasBooted(true)
  }

  useLayoutEffect(() => {
    if (locale === "en" || locale === appliedBundle.locale) return
    let cancelled = false
    const settle = (messages: AbstractIntlMessages | null) => {
      if (cancelled) return
      setAttempt((current) =>
        current.locale === locale && current.attemptId === attemptId
          ? { ...current, messages }
          : current
      )
    }
    getMessagesForLocale(locale)
      .then(settle)
      .catch((err) => {
        if (cancelled) return
        console.error("[i18n] load locale messages failed:", err)
        settle(null)
      })
    return () => {
      cancelled = true
    }
  }, [locale, attemptId, appliedBundle.locale])

  const retryMessages = () =>
    setAttempt((current) =>
      current === attempt ? { locale, attemptId: attemptId + 1 } : current
    )

  const { locale: messagesLocale, messages } = appliedBundle
  const activeIntlLocale = toIntlLocale(messagesLocale)
  const dir = localeDirection(messagesLocale)

  const contextValue = useMemo<AppI18nContextValue>(
    () => ({
      appLocale,
      languageSettings,
      languageSettingsLoaded,
      setLanguageSettings,
    }),
    [appLocale, languageSettings, languageSettingsLoaded, setLanguageSettings]
  )

  return (
    <AppI18nContext.Provider value={contextValue}>
      <NextIntlClientProvider
        locale={activeIntlLocale}
        messages={messages}
        timeZone={timeZone}
      >
        {/* Radix components take their direction from context, not from the
            page: without this, every Tabs root stamps `dir="ltr"` on itself,
            so in Arabic whatever sits inside a tab (switches, rows, menus)
            stays left-to-right while the page around it is right-to-left. */}
        <Direction.DirectionProvider dir={dir}>
          <DocumentLocale locale={messagesLocale} />
          {hasBooted && failedAttempt && (
            <LanguageRetry onRetry={retryMessages} />
          )}
          {hasBooted ? children : <AppBootLoading />}
        </Direction.DirectionProvider>
      </NextIntlClientProvider>
    </AppI18nContext.Provider>
  )
}
