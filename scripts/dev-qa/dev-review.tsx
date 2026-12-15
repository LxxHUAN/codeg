import { createRoot } from "react-dom/client"
import { NextIntlClientProvider } from "next-intl"
import messages from "../../src/i18n/messages/zh-CN.json"
import { DevReviewSection } from "../../src/components/personal-agent/dev-review-section"

createRoot(document.getElementById("root")!).render(
  <NextIntlClientProvider locale="zh-CN" messages={messages}>
    <DevReviewSection
      review={{
        version: 2,
        ui: true,
        items: [
          { id: "R1", label: "查看结果", status: "pass", evidence: "测试通过" },
          {
            id: "R2",
            label: "检查桌面",
            status: "unverified",
            evidence: "缺少桌面回执",
          },
        ],
      }}
    />
  </NextIntlClientProvider>
)
