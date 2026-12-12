import type { useTranslations } from "next-intl"
import type { AppCommandError } from "@/lib/types"

export function localizeGroupChatBindingError(
  error: AppCommandError | null,
  t: ReturnType<typeof useTranslations<never>>
): string | undefined {
  switch (error?.code) {
    case "binding_rev_conflict":
      return t("GroupChat.bindingRevisionConflict")
    case "idempotency_conflict":
      return t("GroupChat.bindingIdempotencyConflict")
    case "room_rebinding":
      return t("GroupChat.roomRebinding")
    case "room_task_owned":
    case "session_busy": {
      const { blockingConversationIds, taskIds } = error.data ?? {}
      const ids = Array.isArray(blockingConversationIds)
        ? blockingConversationIds.filter((id) => typeof id === "number")
        : []
      const tasks = Array.isArray(taskIds)
        ? taskIds.filter((id) => typeof id === "string")
        : []
      const messages = [
        t(
          error.code === "room_task_owned"
            ? "GroupChat.bindingTaskOwned"
            : "GroupChat.bindingSessionBusy"
        ),
      ]
      if (ids.length)
        messages.push(
          t("GroupChat.bindingConversationIds", { ids: ids.join(", ") })
        )
      if (tasks.length)
        messages.push(t("GroupChat.bindingTaskIds", { ids: tasks.join(", ") }))
      return messages.join(" ")
    }
  }
}
