"use client"

import { Plus, Upload } from "lucide-react"
import { useTranslations } from "next-intl"
import { useRef } from "react"
import {
  requestTodoChromeAction,
  TODO_MARKDOWN_ACCEPT,
} from "./todo-chrome-action"

export function TodoPageTitle() {
  const t = useTranslations("Todo")
  return <>{t("title")}</>
}

export function TodoChromeActions({
  buttonClassName,
  iconClassName,
}: {
  buttonClassName: string
  iconClassName: string
}) {
  const t = useTranslations("Todo")
  const input = useRef<HTMLInputElement>(null)
  return (
    <>
      <button
        type="button"
        className={buttonClassName}
        title={t("newGoal")}
        onClick={() => requestTodoChromeAction({ type: "new" })}
      >
        <Plus className={iconClassName} />
      </button>
      <button
        type="button"
        className={buttonClassName}
        title={t("import")}
        onClick={() => input.current?.click()}
      >
        <Upload className={iconClassName} />
      </button>
      {/* Open the picker during the click, even if the lazy page is not ready. */}
      <input
        ref={input}
        type="file"
        className="hidden"
        accept={TODO_MARKDOWN_ACCEPT}
        onChange={(e) => {
          const file = e.target.files?.[0]
          if (file) requestTodoChromeAction({ type: "import", file })
          e.target.value = ""
        }}
      />
    </>
  )
}
