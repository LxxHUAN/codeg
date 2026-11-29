import { useState } from "react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { SubAgentSessionDialog } from "@/components/message/sub-agent-session-dialog"
import type {
  GroupChatRoundProjection,
  GroupChatContribution,
} from "@/lib/group-chat-prompt"
import type { GroupChatRoom } from "@/lib/types"

export function MemberBar({
  room,
  rounds,
  running,
  selected,
  onSelect,
}: {
  room: GroupChatRoom
  rounds: GroupChatRoundProjection[]
  running: boolean
  selected: string | null
  onSelect: (id: string | null) => void
}) {
  const t = useTranslations("GroupChat")
  const [child, setChild] = useState<GroupChatContribution | null>(null)
  const entries = rounds.flatMap((r) => r.contributions)
  const active = room.members.find((m) => m.id === selected)
  const contributions = entries.filter((c) => c.roleId === selected)
  return (
    <>
      <nav
        aria-label={t("members")}
        className="flex items-center gap-2 overflow-x-auto border-b px-4 py-2"
      >
        {[room.lead, ...room.members].map((m, i) => {
          const own = entries.filter((c) => c.roleId === m.id)
          const latest = own[own.length - 1]
          const busy = own.some((c) =>
            ["running", "waiting", "starting"].includes(c.status)
          )
          const status =
            i === 0
              ? running
                ? "running"
                : "idle"
              : busy
                ? "running"
                : latest?.status === "ok"
                  ? "completed"
                  : latest?.status === "err"
                    ? "error"
                    : "idle"
          const id = i === 0 ? null : m.id
          return (
            <Button
              key={m.id}
              size="sm"
              variant={selected === id ? "secondary" : "outline"}
              aria-pressed={selected === id}
              onClick={() => onSelect(id)}
              className="rounded-full"
            >
              <span
                title={status}
                aria-label={status}
                className={`size-2 rounded-full ${status === "running" ? "bg-blue-500" : status === "completed" ? "bg-emerald-500" : status === "error" ? "bg-destructive" : "bg-muted-foreground/50"}`}
              />
              {i === 0 && t("lead") + " · "}
              {m.name}
            </Button>
          )
        })}
      </nav>
      {active && (
        <section className="min-h-0 flex-1 space-y-3 overflow-auto p-4 text-sm">
          <h3 className="font-semibold">
            {active.name} · {contributions.length}
          </h3>
          {rounds.map((r) =>
            r.contributions
              .filter((c) => c.roleId === selected)
              .map((c) => (
                <article key={c.id} className="rounded-lg border p-3">
                  <strong>
                    Round #{r.round} · {c.status}
                  </strong>
                  <p className="whitespace-pre-wrap break-words">
                    {[c.task, c.resultText, c.errorCode]
                      .filter(Boolean)
                      .join("\n")}
                  </p>
                  {c.childConversationId != null && (
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => setChild(c)}
                    >
                      ↗ {active.name} · #{c.childConversationId}
                    </Button>
                  )}
                </article>
              ))
          )}
        </section>
      )}
      {child?.childConversationId != null && (
        <SubAgentSessionDialog
          open
          onOpenChange={(open) => !open && setChild(null)}
          childConversationId={child.childConversationId}
          childConnectionId={child.childConnectionId}
          kickoffTask={child.task}
          identity={{
            agentType: child.agentType,
            assistantId: null,
            assistantName: null,
            botUid: null,
          }}
        />
      )}
    </>
  )
}
