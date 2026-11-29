import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { RefreshCw, X } from "lucide-react"
import { Button } from "@/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { groupChatListWiki, groupChatReadWikiFile } from "@/lib/api"
import type {
  CollabWikiEntry,
  CollabWikiFilePreview,
  GroupChatRoom,
} from "@/lib/types"

export function CollabWikiPanel({
  room,
  onClose,
  revision,
  selected,
  onSelect,
  tab,
  onTab,
}: {
  onClose: () => void
  room: GroupChatRoom
  revision: number
  selected: string | null
  onSelect: (path: string) => void
  tab: string
  onTab: (tab: string) => void
}) {
  const t = useTranslations()
  const [refresh, setRefresh] = useState(0)
  const [entries, setEntries] = useState<CollabWikiEntry[]>([])
  const [preview, setPreview] = useState<CollabWikiFilePreview | null>(null)
  const [safe, setSafe] = useState(false)
  const [listError, setListError] = useState("")
  const [fileError, setFileError] = useState("")
  useEffect(() => {
    let current = true
    groupChatListWiki(room.id)
      .then((result) => {
        if (current) {
          setEntries(result)
          setListError("")
        }
      })
      .catch((e) => current && setListError(String(e)))
    return () => {
      current = false
    }
  }, [room.id, revision, refresh])
  useEffect(() => {
    let current = true
    if (selected)
      groupChatReadWikiFile(room.id, selected)
        .then((result) => {
          if (current) {
            setPreview(result)
            setFileError("")
            setSafe(false)
          }
        })
        .catch((e) => {
          if (current) {
            setPreview(null)
            setFileError(String(e))
          }
        })
    return () => {
      current = false
    }
  }, [room.id, selected, revision, refresh])
  return (
    <aside className="w-72 shrink-0 overflow-y-auto border-l bg-muted/20 p-3 max-xl:w-64 max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-10 max-lg:bg-background max-lg:shadow-xl">
      <Button
        className="ms-auto flex lg:hidden"
        size="icon"
        variant="ghost"
        aria-label={t("LiveFeedback.cancel")}
        onClick={onClose}
      >
        <X />
      </Button>
      <Tabs value={tab} onValueChange={onTab}>
        <TabsList className="w-full">
          <TabsTrigger value="wiki">{t("GroupChat.wiki")}</TabsTrigger>
          <TabsTrigger value="members">{t("GroupChat.members")}</TabsTrigger>
          <TabsTrigger value="rules">协作规范</TabsTrigger>
        </TabsList>
        <TabsContent value="wiki">
          <div className="flex items-center gap-1">
            <code className="min-w-0 flex-1 break-all text-xs">
              {room.collabDir}
            </code>
            <Button
              variant="ghost"
              size="icon"
              aria-label={t("Folder.common.refresh")}
              onClick={() => setRefresh((n) => n + 1)}
            >
              <RefreshCw />
            </Button>
          </div>
          {listError && <p role="alert">{listError}</p>}
          {["root", "outputs", "artifacts"].map((folder) => (
            <section className="my-3" key={folder}>
              <h4 className="font-mono text-xs text-muted-foreground">
                {folder}/
              </h4>
              {entries
                .filter((e) => e.folder === folder)
                .map((e) => (
                  <button
                    key={e.relativePath}
                    className="block w-full break-all rounded px-2 py-1 text-left text-sm hover:bg-muted aria-pressed:bg-muted"
                    aria-pressed={selected === e.relativePath}
                    onClick={() => onSelect(e.relativePath)}
                  >
                    {e.relativePath}
                  </button>
                ))}
            </section>
          ))}
          {fileError && <p role="alert">{fileError}</p>}
          {preview && preview.relativePath === selected && (
            <article className="space-y-2 border-t pt-3">
              <h4 className="break-all font-mono text-xs">
                {preview.relativePath}
              </h4>
              {preview.truncated && (
                <small>
                  {t("Folder.chat.contentParts.codexScript.truncated")}
                </small>
              )}
              {/\.html?$/i.test(preview.relativePath) && (
                <div className="flex gap-1">
                  {[false, true].map((mode) => (
                    <Button
                      key={String(mode)}
                      size="sm"
                      variant={safe === mode ? "secondary" : "ghost"}
                      aria-pressed={safe === mode}
                      onClick={() => setSafe(mode)}
                    >
                      {t(
                        mode
                          ? "HtmlCodePreview.preview"
                          : "HtmlCodePreview.code"
                      )}
                    </Button>
                  ))}
                </div>
              )}
              {safe ? (
                <iframe
                  title={preview.relativePath}
                  sandbox=""
                  referrerPolicy="no-referrer"
                  className="h-96 w-full rounded border bg-white"
                  srcDoc={`<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'">${preview.content}`}
                />
              ) : (
                <pre className="overflow-auto whitespace-pre-wrap break-all rounded border bg-background p-2 text-xs">
                  {preview.content}
                </pre>
              )}
            </article>
          )}
        </TabsContent>
        <TabsContent value="members">
          {[room.lead, ...room.members].map((m) => (
            <section key={m.id} className="border-b py-3">
              <strong>{m.name}</strong>
              <p>
                {m.role} · {m.agentType}
              </p>
              <small>{m.strengths.join(" · ")}</small>
            </section>
          ))}
        </TabsContent>
        <TabsContent value="rules" className="space-y-2">
          <p>
            同轮成员独立评审。跨轮通过 task.md、index.md 和已完成的产物交接。
          </p>
          <p>
            主理人每轮更新 index.md，成员记录写入 artifacts/，交付文件写入
            outputs/。
          </p>
          <p>
            {t("GroupChat.maxRounds")} · {room.maxRounds}
          </p>
        </TabsContent>
      </Tabs>
    </aside>
  )
}
