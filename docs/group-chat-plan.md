# Codeg 群聊机制 & 单 Agent 专家团队 + 协作 Wiki 实施规划（M1 + M2）

> 目标分支：`dev`（`origin/dev`）  
> 核心原则：**极致轻量化、0 SQLite 迁移、0 Sidecar（`codeg-mcp`）重编、100% 复用现有 `DelegationBroker` 与会话基础设施**。

---

## 一、核心架构与运转闭环

### 1. 同构模型：`GroupChatRoom`
- **多 Agent 群聊（`mode = "group"`）**：勾选 ≥2 个不同底层 Agent，指定 1 个支持 `codeg-mcp` 的主 Agent（排除 `open_claw` / `pi` / `cline`）。主 Agent 接收上下文，按成员特长单路或并发调用 `delegate_to_agent`，将结果原子落盘至协作目录并更新 `index.md`，再判断是否进入下一轮，循环直至完成或触及 `max_rounds` 熔断。
- **单 Agent 专家团队（`mode = "team"`）**：仅选 1 个底层 Agent 时自动切换为 WorkBuddy 兼容专家团队模式（加载内置「全栈工程研发专家团」或扫描导入本机 `~/.workbuddy/plugins/cache/` 下 `expertType == "team"` 的 `plugin.json` + `agents/*.md`）。
  - 并发型单 Agent（如 Claude Code / OpenCode / WorkBuddy）：通过现有 `delegate_to_agent` 派发同源子会话，并在子任务 `task` 头部注入对应专家的 `agents/<role>.md` 角色卡（0 Sidecar 改动）；
  - 单写锁型单 Agent（如 Codex）或显式指定 `in_session`：在主会话内按 WorkBuddy SOP 角色分段输出，避免写锁冲突。

### 2. 极简 LLM Wiki 协作目录（双轨产物规范）
```text
<workspace>/.codeg/collab/<room-id>/   # 自动写入 <workspace>/.git/info/exclude，不污染 Git
├── task.md                            # 原始 Query 与验收边界（主理人/宿主写）
├── index.md                           # LLM Wiki 入口：轮次摘要 + 📦产物注册表 + 🔗源码指针（仅主理人写）
├── artifacts/                         # 各轮交付说明 r{N}-{member_id}.md（一文件一写者）
└── outputs/                           # 实体交付产物（HTML 原型 / API JSON / 调研语料等，下游直接 Read 接力）
```
- **无绑定工作区时**：自动回落到 `%APPDATA%/app.codeg/group-chats/<room-id>/collab/`。
- **双轨规范**：独立/中间产物（HTML/契约/报告）落 `outputs/`；项目仓库真实源码改动**绝不拷贝**，直接在原仓库修改并在 `index.md` 登记路径指针。
- **可见性铁律**：同轮并发默认盲评隔离防从众；跨轮接力传 `task.md` + `index.md` 及上游 `outputs/` 路径按需 `Read` 原文，杜绝全文直拼导致的上下文爆炸。
- **零额外总结 LLM**：子 Agent 遵循「先 1~2 句核心结论再细节」；主 Agent 顺手维护 `index.md`；前端复用 Codeg 既有 `parseCodegMcpToolCall` / `delegateCallTaskId` / `buildDelegationTaskRows` / `use-delegation-card-model` 机制按 `[Round #N | Role: <id>]` 确定性投影 `MemberBar` 与轮次链；运行中「立即收束」直接复用 Codeg 现有 `submitSessionFeedback` / `useSessionFeedback` 通道，并在 UI 清晰区分「已排队待读取」与「已收束」（轮次上限作为编排软约束 + 用户随时可收束/中止）。

---

## 二、精确任务拆解与 Codex 模型分级指派

### Task 1（中等难度 → Codex `gpt-6.2-sol`, `reasoning_effort="max"`）：Rust 后端核心与 Tauri/Web 路由
- **新增文件**：
  1. `src-tauri/src/models/group_chat.rs`：房间模型（`GroupChatRoom`、`GroupMemberSpec`、`GroupChatMode`、`SingleExecPolicy`、`CreateGroupChatRoomRequest`、`UpdateGroupChatRoomRequest`、`WorkBuddyExpertTeamTemplate`、`CollabWikiEntry`、`CollabWikiFilePreview`、`SyncGroupTaskRequest` 等）。
  2. `src-tauri/src/group_chat.rs`：
     - 房间注册表并发安全原子 CRUD（`<data_dir>/group-chats/rooms.json`，由进程级静态 `Mutex<()>` 保护完整 read-modify-write 临界区，先写 `.tmp` 再原子替换）；
     - 协作目录初始化（`<workspace>/.codeg/collab/<room_id>/` 或 `<data_dir>/group-chats/<room_id>/collab/`），返回宿主解析后的 `collab_dir` 绝对路径，并自动向 `<workspace>/.git/info/exclude` 追加 `.codeg/collab/`（幂等，若非 git 仓库跳过）；
     - `sync_task`：写入 `task.md` 并初始化/追加 `index.md`，返回更新后的 `collab_dir` 与条目摘要；
     - `list_wiki_entries` & `read_wiki_file`：严格复用 `crate::todo_fs::safe_relative` + `canonicalize()` 校验留在 `collab_dir` 内、拒绝符号链接、限制最大预览字节（256 KB）；
     - `list_workbuddy_teams`：返回内置「全栈工程研发专家团」+ 统一通过 `dirs::home_dir()` 定位 `<home>/.workbuddy/plugins/cache/{experts,my-experts}/*/*/.codebuddy-plugin/plugin.json` 扫描 `expertType == "team"` 专家团包并读取各 `agents/<id>.md`；
     - 完整单元测试（CRUD、并发锁、路径穿越拦截、`.git/info/exclude` 幂等、WorkBuddy manifest 解析）。
  3. `src-tauri/src/commands/group_chat.rs`：8 个 Tauri command（`group_chat_list_rooms`、`group_chat_create_room`、`group_chat_update_room`、`group_chat_delete_room`、`group_chat_list_workbuddy_teams`、`group_chat_sync_task`、`group_chat_list_wiki`、`group_chat_read_wiki_file`）。
  4. `src-tauri/src/web/handlers/group_chat.rs`：对应的 8 个 Axum Web handlers（复用 `ensure_web_path_allowed` 安全边界校验）。
- **修改文件**：
  - `src-tauri/src/models/mod.rs`
  - `src-tauri/src/commands/mod.rs`
  - `src-tauri/src/web/handlers/mod.rs`
  - `src-tauri/src/web/router.rs`
  - `src-tauri/src/lib.rs`
- **硬约束**：0 SQLite 迁移、不修改 `src-tauri/src/acp/delegation/` 与 3 个 Sidecar、不触碰工作区已有未提交改动。
- **验收命令**：`cargo test --lib group_chat` + `cargo check --lib`（覆盖 Tauri desktop 命令层）+ `cargo check --bin codeg-server --no-default-features --features server-bin`。

### Task 2（中等难度 → Codex `gpt-6.2-sol`, `reasoning_effort="max"`）：前端类型、API、Prompt 编排引擎与 Workbench 路由接入
- **新增文件**：
  1. `src/lib/group-chat-prompt.ts`：
     - `AGENT_SUPPORTS_GROUP_LEAD(agentType)`（过滤 `open_claw` / `pi` / `cline`）；
     - `buildGroupChatOrchestrationPrompt(room, userQuery, options)`：生成统一多 Agent 群聊 / 单 Agent 专家团编排提示词（包含角色能力清单/角色卡、协作目录绝对路径、同轮盲评 + 跨轮读 `index.md` 与 `outputs/` 铁律、`[Round #N | Role: <id>]` 派发前缀、双轨产物规范与 `max_rounds` 熔断）；
     - `buildConvergeNowFeedback(room)`：生成给 `submitSessionFeedback` 的「立即收束」高优纠偏指令；
     - `extractRoundProjections(turns, room)`：复用 `parseCodegMcpToolCall`、`delegateCallTaskId`、`buildDelegationTaskRows` 与三层元信息回退（`part.meta` / `part.output` / `laterPolls`），从会话 `MessageTurn[]` 的真实 `delegate_to_agent` 工具调用中确定性提取轮次列表、成员实时状态、`childConversationId` 及产物/引用文件线索；
  2. `src/lib/group-chat-prompt.test.ts`：覆盖多 Agent 群聊、单 Agent 专家团（含单写锁降级）、MCP 过滤与轮次聚合投影单测。
- **修改文件**：
  - `src/lib/types.ts`（新增群聊 TS 类型）
  - `src/lib/api.ts`（新增 `groupChat*` RPC 封装）
  - `src/contexts/workbench-route-context.tsx`（扩展 `WorkbenchRouteId` 加入 `"groupChat"`）
  - `src/lib/sidebar-view-mode-storage.ts`（扩展 `SIDEBAR_NAV_ITEM_IDS` 加入 `"groupChat"`）
  - `src/components/layout/sidebar.tsx`（添加 `groupChat` 导航行与图标 `Users`）
  - `src/components/workbench/workbench-content.tsx`（注册 `groupChat` 页面/标题/操作栏）
  - `src/i18n/messages/*.json`（10 个语言文件补齐 `Folder.sidebar.groupChat` 及 `GroupChat.*` 键）
  - 同步更新受 `SIDEBAR_NAV_ITEM_IDS` / `WORKBENCH_ROUTES` 影响的既有单测（如 `sidebar-view-mode-storage.test.ts`、`workbench-content.test.tsx`）。

### Task 3（困难难度 → Codex `gpt-6.2-astra`, `reasoning_effort="medium"`）：群聊工作台完整 UI（三栏 + 真实会话联调 + MemberBar + 协作 Wiki 实时抽屉）
- **新增文件**（目录 `src/components/group-chat/`）：
  1. `group-chat-page.tsx`（导出 `GroupChatPage`、`GroupChatPageTitle`、`GroupChatChromeActions`）：
     - 左栏：房间列表（群聊/专家团角标、成员头像堆叠、新建/删除按钮）；
     - 中栏：
       - 顶部状态栏（模式角标、底层执行器提示、运行中显示「⚡ 立即收束」调用 `submitSessionFeedback` / `useSessionFeedback` 并区分「待读取 / 已收束」状态、右栏 Wiki 抽屉开关）；
       - `MemberBar`（主理人 + 各成员状态胶囊，点击某成员展示其委派记录并可一键打开 `SubAgentSessionDialog` 查看真实子会话）；
       - `RoundChainStrip`（可折叠轮次聚合卡片，展示每轮调用成员、产物/读取胶囊点击联动右侧 Wiki）；
       - 真实主会话时间线（复用现有 `MessageListView` + `useAcpActions` / `useAcpEvent` 明确处理建连/绑定/重开流程：首次发送调用 `createConversation` 或 `createChatConversation` → `groupChatUpdateRoom` 绑定 `conversationId` → `connect` 建连 → `groupChatSyncTask` 写 `task.md`/`index.md` → 发送编排 Prompt；已有 `conversationId` 时先拉取历史并按需重连）；
       - 底部轻量化输入区（`@成员` 快捷芯片 + 非受控/轻状态输入，严格规避 `codeg二开避坑记录.md` #11 WebView2 卡顿红线，禁止离屏 rAF 动画）。
  2. `create-group-dialog.tsx`：新建群聊/专家团弹窗（勾选 ≥2 个 Agent 自动切群聊并选主 Agent；仅剩 1 个 Agent 自动切 WorkBuddy 专家团，可选内置或本机导入专家团与单 Agent 执行策略；支持绑定已有工作区目录）。
  3. `member-bar.tsx`：主理人/成员状态条与子流弹窗联动。
  4. `round-chain-strip.tsx`：基于 `extractRoundProjections` 的轻量可折叠轮次链。
  5. `collab-wiki-panel.tsx`：右侧抽屉 3 Tab（`协作 Wiki` 实时文件树 + `task.md`/`index.md`/`outputs/`/`artifacts/` 预览 + HTML 文件安全沙箱预览/源码切换；`成员/专家团` 角色卡详情；`协作规范` 速览），支持刷新按钮与回合结束自动刷新。
  6. `group-chat-page.test.tsx`：覆盖房间创建（多 Agent 群聊 vs 单 Agent 自动切专家团）、发送消息触发 `groupChatSyncTask` + 编排 Prompt、协作 Wiki 文件树点击预览、以及「立即收束」反馈发送。

---

## 三、验收标准与提交流程

1. **规划验收**：Claude Code + Codex CLI + OpenCode 三方评审本规划无硬伤后动工。
2. **构建与测试验收**：
   - Rust：`cargo test --lib group_chat` 全通过，`cargo check --bin codeg-server --no-default-features --features server-bin` 0 错误；
   - Frontend：`pnpm vitest run` 新增及关联单测全通过，`pnpm exec tsc --noEmit` 0 错误。
3. **代码独立验收**：由 **Claude Code** 与 **OpenCode** 分别独立审查最终 `git diff`（架构/安全/WebView2 性能/边界条件/测试覆盖），如有阻塞项交由 Codex 修复直至双方放行。
4. **提交交付**：仅暂存本次新增/修改文件（不误混用户既有未提交改动），提交并推送至 `origin/dev`。
