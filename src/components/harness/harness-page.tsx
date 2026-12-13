"use client"

import { type ComponentType } from "react"

import { useHarnessView } from "@/contexts/harness-view-context"
import type { HarnessSectionId } from "@/lib/harness-sections"
import { DiscoverSection } from "./discover/discover-section"
import { ExtensionsSection } from "./extensions/extensions-section"
import { harnessPanelId, harnessTabId } from "./harness-section-nav"
import { HarnessInstallDialogs } from "./install/harness-install-dialogs"
import { McpSection } from "./mcp/mcp-section"
import { PacksSection } from "./packs/packs-section"
import { PluginsSection } from "./plugins/plugins-section"
import { SkillsSection } from "./skills/skills-section"

const SECTION_VIEWS: Record<HarnessSectionId, ComponentType> = {
  discover: DiscoverSection,
  mcp: McpSection,
  skills: SkillsSection,
  plugins: PluginsSection,
  packs: PacksSection,
  extensions: ExtensionsSection,
}

/**
 * The Harness route page: the current section, under the section tabs the
 * page's title carries in the window-chrome strip (`HarnessPageTitle`).
 *
 * The page keeps nothing of its own. Which section is current, and whatever a
 * section wants back after the user has been to a conversation and returned,
 * lives in the always-mounted `HarnessViewProvider` — this component is
 * unmounted every time the route is left.
 *
 * Only the current section is mounted: each reads what it shows when it is
 * opened, and keeps whatever must outlive it in the provider's slots.
 */
export function HarnessPage() {
  const { section } = useHarnessView()
  const SectionView = SECTION_VIEWS[section]

  return (
    // No background of its own: the route overlay already paints
    // `bg-background ws-transparent-bg` (workspace/layout.tsx), so an opaque
    // layer here would hide the workspace background image behind the page.
    <div className="@container/harness flex h-full min-h-0 flex-col">
      <div
        key={section}
        id={harnessPanelId(section)}
        role="tabpanel"
        aria-labelledby={harnessTabId(section)}
        className="min-h-0 min-w-0 flex-1 overflow-hidden outline-none"
      >
        <SectionView />
      </div>
      {/* Opened from Discover and from the MCP section alike, so drawn
          by the page: a dialog in progress stays up whichever section is
          on show. */}
      <HarnessInstallDialogs />
    </div>
  )
}
