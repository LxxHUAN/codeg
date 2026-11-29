import { useTranslations } from "next-intl"
import type { GroupChatRoundProjection } from "@/lib/group-chat-prompt"
import type { GroupChatRoom } from "@/lib/types"
import { Badge } from "@/components/ui/badge"

export function RoundChainStrip({
  rounds,
  room,
  onSelectWikiFile,
}: {
  rounds: GroupChatRoundProjection[]
  room: GroupChatRoom
  onSelectWikiFile: (path: string) => void
}) {
  const t = useTranslations("GroupChat")
  return (
    <details className="border-b bg-muted/20 px-4 py-2 text-xs">
      <summary className="cursor-pointer font-medium">
        {t("rounds")} · {rounds.length} / {room.maxRounds}
      </summary>
      <div className="flex gap-2 overflow-x-auto">
        {rounds.map(({ round, contributions }) => (
          <section
            key={round}
            className="mt-2 min-w-48 rounded-lg border bg-background p-2"
          >
            <strong>Round #{round}</strong>
            {contributions.map((c) => (
              <div key={c.id} className="mt-1">
                {room.members.find((m) => m.id === c.roleId)?.name ??
                  c.roleId ??
                  c.agentType}{" "}
                · {c.status}
                {c.durationMs != null &&
                  ` · ${(c.durationMs / 1000).toFixed(1)} s`}
                <div className="flex flex-wrap gap-1">
                  {[...c.outputPaths, ...c.artifactPaths].map((path) => (
                    <button key={path} onClick={() => onSelectWikiFile(path)}>
                      <Badge variant="outline">{path}</Badge>
                    </button>
                  ))}
                </div>
              </div>
            ))}
          </section>
        ))}
      </div>
    </details>
  )
}
