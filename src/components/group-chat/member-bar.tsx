"use client"

import { memo, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import type { GroupChatRoom } from "@/lib/types"

const STATUS_INTERVAL_MS = 500
export type MemberStatus = "idle" | "queued" | "running" | "completed" | "error"
const colors: Record<MemberStatus, string> = {
  idle: "bg-muted-foreground/50",
  queued: "bg-amber-500",
  running: "bg-blue-500",
  completed: "bg-emerald-500",
  error: "bg-destructive",
}

export const MemberBar = memo(function MemberBar({
  room,
  statuses,
  selected,
  onSelect,
}: {
  room: GroupChatRoom
  statuses: ReadonlyMap<string, MemberStatus>
  selected: string | null
  onSelect: (id: string | null) => void
}) {
  const t = useTranslations("GroupChat")
  const [displayed, setDisplayed] = useState(statuses)
  const lastUpdate = useRef(0)
  useEffect(() => {
    if (
      displayed.size === statuses.size &&
      Array.from(statuses).every(
        ([member, status]) => displayed.get(member) === status
      )
    )
      return
    let timer: ReturnType<typeof setTimeout> | undefined
    function schedule() {
      clearTimeout(timer)
      if (document.hidden) return
      const delay = Math.max(
        0,
        STATUS_INTERVAL_MS - (Date.now() - lastUpdate.current)
      )
      timer = setTimeout(() => {
        lastUpdate.current = Date.now()
        setDisplayed(statuses)
      }, delay)
    }
    schedule()
    document.addEventListener("visibilitychange", schedule)
    return () => {
      clearTimeout(timer)
      document.removeEventListener("visibilitychange", schedule)
    }
  }, [displayed, statuses])
  return (
    <nav
      aria-label={t("members")}
      className="flex items-center gap-2 overflow-x-auto border-b px-4 py-2"
    >
      {[room.lead, ...room.members].map((member) => {
        const status = displayed.get(member.id) ?? "idle"
        const pressed = selected === member.id
        return (
          <Button
            key={member.id}
            type="button"
            size="sm"
            variant={pressed ? "secondary" : "outline"}
            aria-pressed={pressed}
            aria-description={t(`memberStatus.${status}`)}
            onClick={() => onSelect(pressed ? null : member.id)}
            className="rounded-full"
          >
            <span
              title={t(`memberStatus.${status}`)}
              aria-hidden="true"
              className={`size-2 rounded-full ${colors[status]}`}
            />
            {member.id === room.lead.id && t("lead") + " · "}
            {member.name}
          </Button>
        )
      })}
    </nav>
  )
})
