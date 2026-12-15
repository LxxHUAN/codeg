"use client"

import { Dialog } from "@/components/ui/dialog"
import type { TodoGoalDetail } from "@/lib/types"
import { TodoVersionedDispatch } from "./todo-versioned-dispatch"

type DispatchProps = {
  goal: TodoGoalDetail
  subgoalIndex: number | null
  subgoalId?: string | null
  open: boolean
  onOpenChange: (open: boolean) => void
  onGoalChanged: (goal: TodoGoalDetail) => void
  onRefreshGoal: () => Promise<void>
}

export function TodoDispatchDialog({
  goal,
  subgoalIndex,
  subgoalId,
  open,
  onOpenChange,
  onGoalChanged,
  onRefreshGoal,
}: DispatchProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open && (
        <TodoVersionedDispatch
          key={`${goal.id}-${subgoalId ?? "goal"}`}
          goal={goal}
          subgoalId={subgoalId ?? null}
          subgoalIndex={subgoalIndex}
          onClose={() => onOpenChange(false)}
          onGoalChanged={onGoalChanged}
          onRefreshGoal={onRefreshGoal}
        />
      )}
    </Dialog>
  )
}
