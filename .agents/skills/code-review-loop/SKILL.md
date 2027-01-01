---
name: code-review-loop
description: >-
  LANRemote 项目多轮闭环代码审查与修复工作流（最多 5 轮，高性价比省 Token 版）：第 1 步对抗式代码审查 →
  第 2 步源码级核实 MUST_FIX 问题是否真实存在（剔除误报） → 第 3 步定点修复确认存在的必改缺陷并运行定向门禁验证 →
  第 4 步仅对本轮修复产生的增量 diff 重走 Review 流程直至零必改问题或达到 5 轮上限。每当用户要求“走代码 review 工作流”、
  “review 并确认后修复再复审”、“闭环代码审查”或输入 `/code-review-loop` 时激活本技能。
---

# LANRemote 闭环代码审查工作流（最多 5 轮 · 省 Token 版）

本工作流为 LANRemote 仓库提供**审查 → 源码核真 → 根因修复与定向门禁 → 增量复审收敛**的四步闭环流程，硬性上限为 **`MAX_ROUNDS = 5`** 与可配置 **`max_tokens`** 预算。

项目专项检查点与门禁清单见（脚本会自动按 `<!-- SLICE:... -->` 切片零 Token 内联）：
- [lanremote-review-checklist.md](./references/lanremote-review-checklist.md)

---

## 工作流状态机（单轮 4 步，最多 5 轮）

```text
Round 1 (全量改动，过滤噪音与删除大文件) / Round 2..=5 (仅上一轮修复的增量 diff):
  Step 1: 对抗式代码审查 (Review — 内联清单 + 限幅 diff，小改动自动合并为 1 个 Agent)
            ├── MUST_FIX 候选 == 0  ──► 跳过 Step 2（0 Token），立即收敛输出报告
            ↓ (> 0)
  Step 2: 源码级真实性核查 (Fact-Check — 仅核查 MUST_FIX，预注入 ±35 行代码片段，默认 flash 模型)
            ├── CONFIRMED MUST_FIX == 0  ──► 提前收敛，输出最终审查报告
            ↓ (> 0)
  Step 3: 根因修复确认问题 + 仅跑受影响模块的定向门禁 (Fix & Targeted Gates)
            ↓
  Step 4: 若 r < 5 则 Python 生成本轮精确增量 diff，进入 Round r + 1 仅复审修改过的文件；
          若 r == 5 则执行一次只读增量终态复核并立即停止（严禁进入第 6 轮修改）
```

---

## 内置省 Token 优化（不牺牲审查质量）

1. **零 Token Python Diff 与噪音过滤**：自动跳过 `Cargo.lock`、图片/二进制/构建产物与 `docs/tasks/`；被删除的大文件（如重构移除的旧桥接文件）仅列一行文件名，不灌入上万行 diff。
2. **Round 2+ 纯增量复审**：第 3 步前记录工作区文件快照，修复后用 Python `difflib` 生成精确增量 unified diff，第 2–5 轮**只审查上一轮实际修改的文件**并核对 `fixed_ids` 是否根治及引入回归。
3. **动态合并与空切片跳过**：0 改动切片不启动 Agent；第 1 轮总改动文件 `≤ 8` 个或增量复审 `≤ 10` 个时自动合并为 **1 个 Reviewer**。
4. **清单与代码片段内联**：按 `<!-- SLICE:... -->` 零 Token 提取清单；第 2 步为每条 `MUST_FIX` 预提取 `±35` 行带行号代码片段，减少多轮 `read_file` 导致的 `cache_read` $O(T^2)$ 膨胀。
5. **模型分层与跳过无效步骤**：第 1 步审查与第 3 步复杂根因修复保留 `inherit` 强模型；第 2 步核真默认用 `flash` 轻量模型；若第 1 步无 `MUST_FIX` 候选则直接跳过第 2 步。
6. **双重预算硬上限**：同时强制钳制 `max_rounds <= 5` 与 `max_tokens`（默认 `12_000_000`，含 `cache_read_tokens`），超限优雅停止并输出已完成轮次结果。

---

## 执行方式

### 方式 A：调用 `run_workflow` 自动编排（推荐）

- `ScriptPath`: `<项目根目录>/.agents/skills/code-review-loop/scripts/review_fix_workflow.py`（传入工作区绝对路径）
- `Description`: `"LANRemote token-efficient review -> verify -> fix -> incremental re-review loop (max 5 rounds)"`
- `Args`（全部可选）：
  - `"base_ref"`: 对比基线 Git 引用，默认 `"HEAD"`。
  - `"paths"`: 进一步限定审查的路径前缀列表（如 `["crates/lanremote-core/"]`），默认审查全部未提交代码改动。
  - `"scope"`: 附加给 Reviewer 的范围说明文本，默认 `""`。
  - `"max_rounds"`: 最大轮次（整数 `1..=5`，默认 `5`）。
  - `"max_tokens"`: 总 Token 硬上限（含 `cache_read_tokens`），默认 `12000000`。
  - `"review_model"`: 第 1 步审查模型档位，默认 `"inherit"`。
  - `"verify_model"`: 第 2 步源码核真模型档位，默认 `"flash"`。
  - `"fix_model"`: 第 3 步修复模型档位，默认 `"inherit"`。
  - `"max_diff_chars_per_slice"`: 每个审查批次内联 diff 上限字符数，默认 `36000`。

### 方式 B：主 Agent 分步手工调度规范

当改动极小或需手工调度子 Agent 时，同样遵循以上四步与省 Token 纪律：
1. **第一步（审查）**：先用脚本/命令行过滤噪音文件并只读取改动文件的 diff（大改动才按 Core / Desktop / Android 拆分，小改动单 Reviewer 完成）；按**正确性 → 可读性 → 性能 → 安全**输出带精确 `文件:行号` 的 `MUST_FIX` / `SUGGESTED`。
2. **第二步（核真）**：仅对 `MUST_FIX` 候选回到真实源码与调用链核查（无 `MUST_FIX` 直接跳过），归类为 `CONFIRMED_MUST_FIX`、`CONFIRMED_SUGGESTED` 与 `FALSE_POSITIVE`（误报直接剔除，严禁盲改）；若确认必改数为 `0` 则立即收敛。
3. **第三步（修复 + 定向门禁）**：仅根因修复 `CONFIRMED_MUST_FIX`，**禁止**自动 `git commit`/`git push`、**禁止**污染本机 `~/Library/Application Support/com.lanremote.LANRemote/config.json`，并按受影响模块跑最小必要门禁（详见 [lanremote-review-checklist.md](./references/lanremote-review-checklist.md)）。
4. **第四步（增量复审，最多 5 轮）**：修复通过后仅针对本轮实际修改的文件及直接调用方重走第一步；若达第 5 轮上限，仅执行一次只读终态核查即停止并显性列出残余项。

---

## 最终输出格式

工作流结束时（提前收敛、预算触顶或达 5 轮上限），引用文件均使用 `[文件名](file:///绝对路径#L起始-L结束)` 链接，并按以下结构输出中文汇总：

1. **闭环执行摘要**：总执行轮次（`X / 5 轮`）、每轮「审查文件数 / 候选数 → 确认必改（剔除误报） → 已修复数」、门禁结果与总 Token 消耗。
2. **修复后的最终代码审查报告**（遵循 `my-code-review` 顺序）：
   - **一句话总体评价**
   - **必须修复**（已收敛清零则写「无」；有残余项则如实列出具体问题 + 修改建议）
   - **建议改进**（可选，非阻塞优化项）
   - **亮点**（简要肯定优秀设计）
