// Starter tasks shown under the composer on an empty chat. Home lists everyday
// work; Code lists common development workflows. Texts are kept here rather
// than in the locale dictionaries because they are long prompts, and only
// English and Chinese variants exist; other languages use English.

export type SuggestionIcon = 'write' | 'summarize' | 'analyze' | 'plan' | 'learn' | 'translate'
  | 'explore' | 'bug' | 'test' | 'review' | 'refactor' | 'docs';

export interface PromptSuggestion {
  id: string;
  icon: SuggestionIcon;
  title: string;
  description: string;
  prompt: string;
}

type Localized = Record<'en' | 'zh', Omit<PromptSuggestion, 'id' | 'icon'>>;
type Entry = { id: string; icon: SuggestionIcon; text: Localized };

const home: Entry[] = [
  { id: 'draft-email', icon: 'write', text: {
    en: { title: 'Draft a message', description: 'Emails, announcements and replies', prompt: 'Help me write a message. Ask who it is for, what I need to say and the tone, then give me a clear draft I can send.' },
    zh: { title: '起草一封邮件', description: '邮件、通知、回复都可以', prompt: '帮我写一封邮件。先问我收件人、要表达的内容和语气，再给我一份可以直接发送的清晰草稿。' },
  } },
  { id: 'summarize-notes', icon: 'summarize', text: {
    en: { title: 'Summarize notes', description: 'Decisions, owners and next steps', prompt: 'Help me summarize my notes. Ask me to paste them, then list the decisions, action items with owners, open questions and next steps.' },
    zh: { title: '整理会议纪要', description: '提炼结论、负责人和下一步', prompt: '帮我整理会议纪要。先让我粘贴记录，然后列出结论、带负责人的待办事项、未决问题和下一步计划。' },
  } },
  { id: 'analyze-data', icon: 'analyze', text: {
    en: { title: 'Analyze data', description: 'Find trends in a table or CSV', prompt: 'Help me analyze some data. Ask me to paste a table or attach a CSV, then describe the key trends, outliers and what they suggest.' },
    zh: { title: '分析一份数据', description: '从表格或 CSV 中找出趋势', prompt: '帮我分析一份数据。先让我粘贴表格或上传 CSV，再说明主要趋势、异常值以及它们意味着什么。' },
  } },
  { id: 'make-plan', icon: 'plan', text: {
    en: { title: 'Plan a project', description: 'Milestones, risks and a timeline', prompt: 'Help me plan a project. Ask about the goal, deadline, team and constraints, then propose milestones, risks and a realistic timeline.' },
    zh: { title: '制定项目计划', description: '里程碑、风险和时间表', prompt: '帮我制定项目计划。先问我目标、截止时间、团队和限制条件，再给出里程碑、风险和可行的时间表。' },
  } },
  { id: 'explain-topic', icon: 'learn', text: {
    en: { title: 'Explain a concept', description: 'Clear explanations with examples', prompt: 'Help me understand a topic. Ask what I want to learn and what I already know, then explain it step by step with examples.' },
    zh: { title: '讲解一个概念', description: '循序渐进，配合示例', prompt: '帮我理解一个主题。先问我想学什么、已经了解多少，再结合示例一步步讲解。' },
  } },
  { id: 'translate', icon: 'translate', text: {
    en: { title: 'Translate and polish', description: 'Natural wording in another language', prompt: 'Help me translate a text. Ask for the text, the target language and the audience, then give a natural translation and note any wording choices.' },
    zh: { title: '翻译并润色', description: '地道自然的译文', prompt: '帮我翻译一段文字。先问我原文、目标语言和读者，再给出自然地道的译文，并说明关键的措辞选择。' },
  } },
];

const code: Entry[] = [
  { id: 'explore-repo', icon: 'explore', text: {
    en: { title: 'Explain this codebase', description: 'Structure, entry points and data flow', prompt: 'Give me an overview of this codebase: the main modules, entry points, how data flows between them, and where to start reading.' },
    zh: { title: '讲解这个代码库', description: '目录结构、入口与数据流', prompt: '帮我梳理这个代码库：主要模块、程序入口、模块之间的数据流，以及应该从哪里开始阅读。' },
  } },
  { id: 'fix-bug', icon: 'bug', text: {
    en: { title: 'Fix a bug', description: 'Reproduce, find the cause, patch it', prompt: 'Help me fix a bug. Ask me to describe the symptom or paste the error, reproduce it, find the root cause, then make and verify the fix.' },
    zh: { title: '修复一个 Bug', description: '复现、定位根因、修复验证', prompt: '帮我修复一个 Bug。先让我描述现象或粘贴报错，复现问题、定位根因，然后修改代码并验证。' },
  } },
  { id: 'add-tests', icon: 'test', text: {
    en: { title: 'Add tests', description: 'Cover a module and its edge cases', prompt: 'Add tests for a part of this project. Ask which module, follow the existing test conventions, cover edge cases and failures, and run them.' },
    zh: { title: '补充单元测试', description: '覆盖模块和边界情况', prompt: '为项目的某个部分补充测试。先问我是哪个模块，遵循现有测试约定，覆盖边界和失败情况，并运行测试。' },
  } },
  { id: 'review-changes', icon: 'review', text: {
    en: { title: 'Review my changes', description: 'Find bugs in the current diff', prompt: 'Review the uncommitted changes in this repository. Look for bugs, missing error handling and unclear code, and list findings by severity.' },
    zh: { title: '审查我的改动', description: '检查当前 diff 中的问题', prompt: '审查这个仓库中未提交的改动。找出 Bug、缺失的错误处理和不清晰的代码，按严重程度列出问题。' },
  } },
  { id: 'refactor', icon: 'refactor', text: {
    en: { title: 'Refactor a module', description: 'Simplify without changing behavior', prompt: 'Help me refactor part of this codebase. Ask which module and the goal, propose a plan, then refactor in small steps while keeping tests green.' },
    zh: { title: '重构一个模块', description: '简化代码，行为不变', prompt: '帮我重构代码库的一部分。先问我是哪个模块和目标，给出方案，再小步重构并保持测试通过。' },
  } },
  { id: 'write-docs', icon: 'docs', text: {
    en: { title: 'Write documentation', description: 'README, API notes or a guide', prompt: 'Help me write documentation for this project. Ask what kind (README, API reference or guide) and the audience, then draft it from the code.' },
    zh: { title: '编写文档', description: 'README、接口说明或使用指南', prompt: '帮我为这个项目编写文档。先问我文档类型（README、接口说明或使用指南）和读者，再根据代码起草。' },
  } },
];

function localize(entries: Entry[], language: string): PromptSuggestion[] {
  const key = language.startsWith('zh') ? 'zh' : 'en';
  return entries.map(({ id, icon, text }) => ({ id, icon, ...text[key] }));
}

export function getPromptSuggestions(mode: 'home' | 'code', language: string): PromptSuggestion[] {
  return localize(mode === 'code' ? code : home, language);
}
