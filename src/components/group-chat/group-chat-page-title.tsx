"use client"

import { useTranslations } from "next-intl"

export function GroupChatPageTitle() {
  return <>{useTranslations("GroupChat")("title")}</>
}
