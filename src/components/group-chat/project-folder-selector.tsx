import { useId } from "react"
import { useTranslations } from "next-intl"
import { DirectoryPathInput } from "@/components/shared/directory-path-input"
import type { GroupChatFolderTarget } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

export function ProjectFolderSelector({
  value,
  onChange,
  disabled,
  initialPath,
  allowNoProject = false,
}: {
  value: GroupChatFolderTarget
  onChange: (target: GroupChatFolderTarget) => void
  disabled?: boolean
  initialPath?: string
  allowNoProject?: boolean
}) {
  const t = useTranslations()
  const pathId = useId()
  const allFolders = useAppWorkspaceStore((state) => state.allFolders)
  const folders = allFolders.filter((folder) => folder.kind === "regular")
  return (
    <div className="space-y-2">
      <label className="block">
        {t("GroupChat.workspace")}
        <select
          className="block w-full rounded-md border bg-background p-2 text-sm"
          value={value.folderId ?? ""}
          disabled={disabled}
          onChange={(event) => {
            const folder = folders.find(
              ({ id }) => String(id) === event.target.value
            )
            onChange(folder ? { folderId: folder.id, path: folder.path } : {})
          }}
        >
          <option value="" disabled={!allowNoProject}>
            {t(
              allowNoProject ? "SystemSettings.none" : "GroupChat.chooseFolder"
            )}
          </option>
          {folders.map(({ id, name, path }) => (
            <option key={id} value={id}>
              {name} — {path}
            </option>
          ))}
        </select>
      </label>
      <div>
        <label htmlFor={pathId}>{t("GroupChat.projectFolderPath")}</label>
        <DirectoryPathInput
          id={pathId}
          value={value.path ?? ""}
          onValueChange={(path) => onChange({ path })}
          placeholder={t("DirectoryBrowser.pathPlaceholder")}
          browseLabel={t("GroupChat.browseProjectFolder")}
          initialPath={initialPath}
          disabled={disabled}
        />
      </div>
      <p className="text-xs text-muted-foreground">
        {t("GroupChat.projectFolderChangeHint")}
      </p>
    </div>
  )
}
