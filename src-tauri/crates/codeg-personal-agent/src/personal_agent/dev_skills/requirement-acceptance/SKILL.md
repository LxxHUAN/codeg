---
name: requirement-acceptance
description: 用户明确发起自动研发时，提取验收条件。
---
按用户原话与最新纠正列出 1–8 个可验证结果，保留原有行为和明确禁区，区别假设。仅关键歧义或项目不明时问用户并说明选项影响。用 project_list 确认项目，直接 dispatch 一次，mode=task、deliverable=change、project_id，sources 包含原始需求与补充。notes 首行用指定标记，随后每行一个条件，格式 R1 空格 结果，连续编号。只要求验证独立组件的条件写作 R1 [component] 结果，整页和端到端体验不能降级，桌面必测用 [desktop]。不替用户增加功能、放宽要求或发布。
界面行为变更选 UI，纯逻辑走代码审查。末尾按需加 Focus: 评审重点（如恢复、跨会话）及 UI 的 Cases: 用例名或操作序列，各一行不超过 160 字。澄清后 for 仍指向原请求。
