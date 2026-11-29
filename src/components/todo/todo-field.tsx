"use client"

import {
  useEffect,
  useRef,
  useState,
  type InputHTMLAttributes,
  type TextareaHTMLAttributes,
} from "react"

/** Draft state stays in the leaf editor: typing never re-renders the workbench. */
function useDebouncedDraft(initial: string, onCommit: (value: string) => void) {
  const [value, setValue] = useState(initial)
  const [isFocused, setIsFocused] = useState(false)
  const [prevInitial, setPrevInitial] = useState(initial)
  const valueRef = useRef(initial)
  const savedRef = useRef(initial)
  if (initial !== prevInitial) {
    setPrevInitial(initial)
    if (!isFocused) {
      setValue(initial)
    }
  }
  useEffect(() => {
    if (!isFocused) {
      valueRef.current = value
      savedRef.current = value
    }
  }, [isFocused, value])
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const commitRef = useRef(onCommit)
  useEffect(() => {
    commitRef.current = onCommit
  }, [onCommit])
  const flush = () => {
    if (timer.current) clearTimeout(timer.current)
    timer.current = null
    if (valueRef.current !== savedRef.current) {
      savedRef.current = valueRef.current
      commitRef.current(valueRef.current)
    }
  }
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current)
      if (valueRef.current !== savedRef.current)
        commitRef.current(valueRef.current)
    },
    []
  )
  const change = (next: string) => {
    valueRef.current = next
    setValue(next)
    if (timer.current) clearTimeout(timer.current)
    timer.current = setTimeout(flush, 500)
  }
  const focus = () => {
    valueRef.current = value
    savedRef.current = initial
    setIsFocused(true)
  }
  const blur = () => {
    flush()
    setIsFocused(false)
  }
  return { value, change, focus, blur }
}

export function TodoTextInput({
  initial,
  onCommit,
  ...props
}: Omit<
  InputHTMLAttributes<HTMLInputElement>,
  "value" | "defaultValue" | "onChange"
> & { initial: string; onCommit: (value: string) => void }) {
  const draft = useDebouncedDraft(initial, onCommit)
  return (
    <input
      {...props}
      value={draft.value}
      onChange={(e) => draft.change(e.target.value)}
      onFocus={(e) => {
        draft.focus()
        props.onFocus?.(e)
      }}
      onBlur={(e) => {
        draft.blur()
        props.onBlur?.(e)
      }}
    />
  )
}

export function TodoTextarea({
  initial,
  onCommit,
  ...props
}: Omit<
  TextareaHTMLAttributes<HTMLTextAreaElement>,
  "value" | "defaultValue" | "onChange"
> & { initial: string; onCommit: (value: string) => void }) {
  const draft = useDebouncedDraft(initial, onCommit)
  return (
    <textarea
      {...props}
      value={draft.value}
      onChange={(e) => draft.change(e.target.value)}
      onFocus={(e) => {
        draft.focus()
        props.onFocus?.(e)
      }}
      onBlur={(e) => {
        draft.blur()
        props.onBlur?.(e)
      }}
    />
  )
}
