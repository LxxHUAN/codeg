import { APP_NAME } from "@/lib/app-themes"

export function GvMark({ className }: { className?: string }) {
  return (
    <svg aria-hidden="true" viewBox="0 0 62 40" className={className}>
      <path
        fill="currentColor"
        d="M31 5H18C8 5 2 13 1 23c-1 8 4 13 13 13h14l4-18H17l-1.4 6h7l-1.1 5H15c-5 0-7-2-6-7 1-6 4-10 10-10h10zM31 5h8l3 21 8-14h8L44 36h-8z"
      />
      <path fill="#ffca28" d="m53 2-5 9h9l5-9z" />
    </svg>
  )
}

export function GvBrand() {
  return (
    <span className="gv-brand">
      <GvMark />
      <span>{APP_NAME}</span>
    </span>
  )
}
