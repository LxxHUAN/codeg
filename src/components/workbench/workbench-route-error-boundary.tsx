"use client"

import { Component, type ReactNode } from "react"
import { useTranslations } from "next-intl"

function WorkbenchRouteError({ error }: { error: unknown }) {
  const t = useTranslations("GeneralSettings")
  return (
    <div
      role="alert"
      className="flex h-full items-center justify-center p-4 text-sm text-muted-foreground"
    >
      {t("loadFailed", {
        message: error instanceof Error ? error.message : String(error),
      })}
    </div>
  )
}

type State = { failure: { error: unknown } | null }

/** Contain a failed page import inside its overlay. */
export class WorkbenchRouteErrorBoundary extends Component<
  { children: ReactNode },
  State
> {
  state: State = { failure: null }

  static getDerivedStateFromError(error: unknown) {
    return { failure: { error } }
  }

  render() {
    const { failure } = this.state
    if (failure) return <WorkbenchRouteError error={failure.error} />
    return this.props.children
  }
}
