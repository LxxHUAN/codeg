import { normalizeTodoPriority } from "./todo-shared"

export function TodoStatusIcon({
  status,
  className = "size-4",
}: {
  status: string
  className?: string
}) {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 20 20"
      className={className}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
    >
      <g
        className={
          status === "done"
            ? "text-emerald-600"
            : status === "active"
              ? "text-amber-500"
              : "text-muted-foreground"
        }
      >
        <circle
          cx="10"
          cy="10"
          r="7.5"
          fill={status === "done" ? "currentColor" : "none"}
          strokeDasharray={status === "planning" ? "3 2" : undefined}
        />
        {status === "active" && (
          <path
            d="M10 4.5a5.5 5.5 0 0 1 0 11z"
            fill="currentColor"
            stroke="none"
          />
        )}
        {status === "paused" && <path d="M8 7v6m4-6v6" />}
        {status === "archived" && <path d="m5 15 10-10" />}
        {status === "done" && <path d="m6 10 3 3 5-6" stroke="white" />}
      </g>
    </svg>
  )
}

export function TodoPriorityIcon({
  priority,
  className = "size-4",
}: {
  priority: string
  className?: string
}) {
  const level = normalizeTodoPriority(priority)
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      className={className}
      fill="currentColor"
    >
      {level === "p0" ? (
        <>
          <rect
            width="14"
            height="14"
            x="1"
            y="1"
            rx="3"
            className="text-orange-600"
          />
          <path d="M8 4v5m0 1.5V12" stroke="white" strokeWidth="1.8" />
        </>
      ) : (
        [1, 2, 3].map((bar) => (
          <rect
            key={bar}
            x={bar * 4 - 3}
            y={14 - bar * 4}
            width="3"
            height={bar * 4}
            rx=".7"
            opacity={bar <= 4 - Number(level[1]) ? 1 : 0.2}
          />
        ))
      )}
    </svg>
  )
}

export function TodoProgressRing({
  done,
  total,
  size = 14,
}: {
  done: number
  total: number
  size?: number
}) {
  const progress = total ? Math.min(1, Math.max(0, done / total)) : 0
  return (
    <svg
      aria-hidden="true"
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
    >
      <circle cx="8" cy="8" r="6" opacity=".18" />
      <circle
        cx="8"
        cy="8"
        r="6"
        pathLength="1"
        strokeDasharray={`${progress} 1`}
        transform="rotate(-90 8 8)"
      />
    </svg>
  )
}
