"use client"

import { useRef, useState } from "react"
import { ListPlus } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { todoAddMessage } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getActiveTransportGeneration } from "@/lib/transport"
import type { TodoAddMessageRequest } from "@/lib/types"
import { announceTodoChanged, requestSelectTodoGoal } from "./todo-shared"

export function AddMessageToTodo({
  request,
  className,
}: {
  request: TodoAddMessageRequest
  className?: string
}) {
  const t = useTranslations("Todo")
  const route = useOptionalWorkbenchRoute()
  const [state, setState] = useState<"ready" | "adding" | "added">("ready")
  const adding = useRef(false)

  const add = async () => {
    if (adding.current || state === "added") return
    adding.current = true
    setState("adding")
    const backend = getActiveTransportGeneration()
    try {
      const goal = await todoAddMessage(request)
      if (backend !== getActiveTransportGeneration()) {
        setState("ready")
        return
      }
      setState("added")
      announceTodoChanged({ goal })
      toast.success(t("messageAdded"), {
        ...(route && {
          action: {
            label: t("openFull"),
            onClick: () => {
              if (backend !== getActiveTransportGeneration()) return
              requestSelectTodoGoal(goal.id)
              route.setRoute("todo")
            },
          },
        }),
      })
    } catch (error) {
      setState("ready")
      if (backend === getActiveTransportGeneration())
        toast.error(toErrorMessage(error))
    } finally {
      adding.current = false
    }
  }

  return (
    <Button
      type="button"
      variant="ghost"
      size="xs"
      className={className}
      disabled={state !== "ready"}
      onClick={() => void add()}
    >
      <ListPlus />
      {t(state === "added" ? "messageAdded" : "addMessage")}
    </Button>
  )
}
