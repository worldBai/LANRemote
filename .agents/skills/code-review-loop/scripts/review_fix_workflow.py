# Antigravity `run_workflow` script for LANRemote's token-efficient 4-step code review loop.
# Optimizations while preserving adversarial review quality:
#   - Zero-token Python git diffing, noise exclusion, and deleted-monolith summarization
#   - Slice-specific checklist sections parsed in Python and inlined (no extra read_file turns)
#   - Empty-slice skipping and automatic single-reviewer merge for small/incremental scopes
#   - Step 2 skips completely when 0 MUST_FIX candidates; otherwise runs on `verify_model` ("flash")
#     with Python-extracted numbered source excerpts (±35 lines)
#   - Round 2+ re-reviews ONLY the exact incremental diff produced by the previous round's Step 3 fixes
#   - Hard caps on both rounds (MAX_ROUNDS = 5) and total token spend (`max_tokens`)

import asyncio
import difflib
import fnmatch
import json
import os
import re
import subprocess

HARD_MAX_ROUNDS = 5
PER_FILE_DIFF_CAP = 6_000
SMALL_INITIAL_MERGE_THRESHOLD = 8
SMALL_INCREMENTAL_MERGE_THRESHOLD = 10
EXCERPT_PAD_LINES = 35
EXCERPT_MAX_LINES = 140

WORKSPACE_ROOT = (globals().get("WORKSPACES") or (os.getcwd(),))[0]
CHECKLIST_PATH = os.path.join(
    WORKSPACE_ROOT,
    ".agents/skills/code-review-loop/references/lanremote-review-checklist.md",
)

raw_args = globals().get("args") or {}
base_ref = str(raw_args.get("base_ref", "HEAD"))
scope_note = str(raw_args.get("scope", "")).strip()
path_filters = raw_args.get("paths") or []
if isinstance(path_filters, str):
    path_filters = [p.strip() for p in path_filters.split(",") if p.strip()]
path_filters = [p.replace("\\", "/").lstrip("./") for p in path_filters]

requested_rounds = int(raw_args.get("max_rounds", HARD_MAX_ROUNDS))
max_rounds = min(max(requested_rounds, 1), HARD_MAX_ROUNDS)
max_tokens = int(raw_args.get("max_tokens", 12_000_000))
review_model = str(raw_args.get("review_model", "inherit"))
verify_model = str(raw_args.get("verify_model", "flash"))
fix_model = str(raw_args.get("fix_model", "inherit"))
max_diff_chars_per_slice = int(raw_args.get("max_diff_chars_per_slice", 36_000))

NOISE_DIR_PREFIXES = (
    "docs/tasks/",
    "dist/",
    "target/",
    "android/build/",
    "android/.gradle/",
    "android/app/build/",
    "android/app/src/main/jniLibs/",
)
NOISE_EXACT_NAMES = {
    "Cargo.lock",
}
NOISE_GLOBS = (
    "*.png",
    "*.jpg",
    "*.jpeg",
    "*.webp",
    "*.ico",
    "*.icns",
    "*.apk",
    "*.aab",
    "*.exe",
    "*.zip",
    "*.so",
    "*.dylib",
    "*.dll",
    "*.der",
    "*.pem",
    "*.jks",
    "*.keystore",
)

SLICE_DEFS = (
    (
        "core",
        "Core, Protocol & Platform FFI",
        ("crates/lanremote-protocol/", "crates/lanremote-platform/", "crates/lanremote-core/"),
    ),
    (
        "desktop",
        "Desktop GPU App UI",
        ("crates/lanremote-app/",),
    ),
    (
        "android",
        "Android JNI/Compose, CI/Scripts & Tooling",
        ("crates/lanremote-android/", "android/", "scripts/", ".github/", ".agents/"),
    ),
)

REVIEW_SLICE_SCHEMA = {
    "type": "object",
    "required": ["slice", "summary", "findings", "highlights"],
    "properties": {
        "slice": {"type": "string"},
        "summary": {"type": "string"},
        "findings": {
            "type": "array",
            "items": {
                "type": "object",
                "required": [
                    "id",
                    "severity",
                    "category",
                    "file",
                    "lines",
                    "title",
                    "claim",
                    "suggested_fix",
                ],
                "properties": {
                    "id": {"type": "string"},
                    "severity": {"type": "string", "enum": ["MUST_FIX", "SUGGESTED"]},
                    "category": {
                        "type": "string",
                        "enum": ["correctness", "readability", "performance", "security"],
                    },
                    "file": {"type": "string"},
                    "lines": {"type": "string"},
                    "title": {"type": "string"},
                    "claim": {"type": "string"},
                    "suggested_fix": {"type": "string"},
                },
            },
        },
        "highlights": {"type": "array", "items": {"type": "string"}},
    },
}

VERIFY_SCHEMA = {
    "type": "object",
    "required": ["confirmed_must_fix", "confirmed_suggested", "false_positives"],
    "properties": {
        "confirmed_must_fix": {
            "type": "array",
            "items": {
                "type": "object",
                "required": ["id", "file", "lines", "title", "root_cause_proof", "fix_plan"],
                "properties": {
                    "id": {"type": "string"},
                    "file": {"type": "string"},
                    "lines": {"type": "string"},
                    "title": {"type": "string"},
                    "root_cause_proof": {"type": "string"},
                    "fix_plan": {"type": "string"},
                },
            },
        },
        "confirmed_suggested": {
            "type": "array",
            "items": {
                "type": "object",
                "required": ["id", "file", "lines", "title", "note"],
                "properties": {
                    "id": {"type": "string"},
                    "file": {"type": "string"},
                    "lines": {"type": "string"},
                    "title": {"type": "string"},
                    "note": {"type": "string"},
                },
            },
        },
        "false_positives": {
            "type": "array",
            "items": {
                "type": "object",
                "required": ["id", "file", "reason_rejected"],
                "properties": {
                    "id": {"type": "string"},
                    "file": {"type": "string"},
                    "reason_rejected": {"type": "string"},
                },
            },
        },
    },
}

FIX_SCHEMA = {
    "type": "object",
    "required": ["fixed_ids", "touched_files", "verification_commands", "all_gates_passed", "notes"],
    "properties": {
        "fixed_ids": {"type": "array", "items": {"type": "string"}},
        "touched_files": {"type": "array", "items": {"type": "string"}},
        "verification_commands": {"type": "array", "items": {"type": "string"}},
        "all_gates_passed": {"type": "boolean"},
        "notes": {"type": "string"},
    },
}


# ---------------------------------------------------------------------------
# Zero-token Python helpers: checklist parsing, git diffing, excerpting
# ---------------------------------------------------------------------------

def normalize_rel_path(path, workspace_root=WORKSPACE_ROOT):
    p = str(path or "").strip().replace("\\", "/")
    if p.startswith(workspace_root.replace("\\", "/").rstrip("/") + "/"):
        p = p[len(workspace_root.rstrip("/")) + 1 :]
    while p.startswith("./"):
        p = p[2:]
    return p


def is_noise_path(rel_path):
    p = normalize_rel_path(rel_path)
    if not p:
        return True
    base = os.path.basename(p)
    if base in NOISE_EXACT_NAMES:
        return True
    for prefix in NOISE_DIR_PREFIXES:
        if p.startswith(prefix) or ("/" + prefix) in p:
            return True
    lower = base.lower()
    for pat in NOISE_GLOBS:
        if fnmatch.fnmatch(lower, pat):
            return True
    return False


def matches_path_filters(rel_path, filters):
    if not filters:
        return True
    p = normalize_rel_path(rel_path)
    return any(p == f or p.startswith(f.rstrip("/") + "/") or p.startswith(f) for f in filters)


def load_checklist_sections(checklist_path=CHECKLIST_PATH):
    """Extract `<!-- SLICE:name --> ... <!-- END:name -->` sections with zero LLM tokens."""
    if not os.path.isfile(checklist_path):
        return {}
    with open(checklist_path, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    pattern = re.compile(
        r"<!--\s*SLICE:([a-zA-Z0-9_-]+)\s*-->(.*?)<!--\s*END:\1\s*-->",
        re.DOTALL,
    )
    sections = {}
    for match in pattern.finditer(text):
        sections[match.group(1).strip()] = match.group(2).strip()
    return sections


def _run_git(workspace_root, git_args):
    proc = subprocess.run(
        ["git", *git_args],
        cwd=workspace_root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr.decode("utf-8", errors="replace")


def _read_text_safe(abs_path):
    try:
        with open(abs_path, "rb") as f:
            raw = f.read()
        if b"\x00" in raw[:4096]:
            return None
        return raw.decode("utf-8", errors="replace")
    except OSError:
        return None


def _git_show_text(workspace_root, ref, rel_path):
    rc, out, _ = _run_git(workspace_root, ["show", f"{ref}:{rel_path}"])
    if rc != 0 or b"\x00" in out[:4096]:
        return None
    return out.decode("utf-8", errors="replace")


def collect_initial_changes(workspace_root, ref="HEAD", filters=None):
    """Classify workspace changes into code changed/deleted/untracked lists without noise."""
    filters = filters or []
    changed_set = set()
    deleted_set = set()
    untracked_set = set()
    skipped_noise = []

    def _record(rel, target_set):
        rel = normalize_rel_path(rel, workspace_root)
        if not rel or not matches_path_filters(rel, filters):
            return
        if is_noise_path(rel):
            skipped_noise.append(rel)
            return
        target_set.add(rel)

    # 1. Tracked changes relative to `ref` (handles non-HEAD `base_ref` and renames accurately).
    rc, out, _ = _run_git(workspace_root, ["diff", "--name-status", "-z", ref])
    if rc == 0 and out:
        tokens = out.split(b"\x00")
        i = 0
        while i < len(tokens) and tokens[i]:
            status = tokens[i].decode("utf-8", errors="replace")
            i += 1
            if not status:
                continue
            code = status[0]
            if code in ("R", "C") and i + 1 < len(tokens):
                old_p = tokens[i].decode("utf-8", errors="replace")
                new_p = tokens[i + 1].decode("utf-8", errors="replace")
                i += 2
                _record(old_p, deleted_set)
                _record(new_p, changed_set)
            elif i < len(tokens):
                p = tokens[i].decode("utf-8", errors="replace")
                i += 1
                if code == "D":
                    _record(p, deleted_set)
                else:
                    _record(p, changed_set)

    # 2. Working tree status (captures staged-new and untracked files with `-uall`).
    rc_s, out_s, _ = _run_git(workspace_root, ["status", "--porcelain", "-z", "-uall"])
    if rc_s == 0 and out_s:
        tokens = out_s.split(b"\x00")
        i = 0
        while i < len(tokens) and tokens[i]:
            entry = tokens[i].decode("utf-8", errors="replace")
            i += 1
            if len(entry) < 4:
                continue
            xy = entry[:2]
            path_part = entry[3:]
            if xy[0] in ("R", "C") or xy[1] in ("R", "C"):
                # In `-z` porcelain, rename emits `<new>\0<old>\0`.
                old_part = tokens[i].decode("utf-8", errors="replace") if i < len(tokens) else ""
                i += 1
                if old_part:
                    _record(old_part, deleted_set)
                _record(path_part, changed_set)
            elif xy == "??":
                _record(path_part, untracked_set)
            elif "D" in xy and not os.path.isfile(os.path.join(workspace_root, path_part)):
                _record(path_part, deleted_set)
            else:
                _record(path_part, changed_set)

    # Remove any path that exists as changed from deleted, and deduplicate untracked vs changed.
    deleted_set -= changed_set
    untracked_set -= changed_set
    untracked_set -= deleted_set

    return {
        "changed_files": sorted(changed_set),
        "deleted_files": sorted(deleted_set),
        "untracked_files": sorted(untracked_set),
        "skipped_noise": sorted(set(skipped_noise)),
    }


def classify_slice(rel_path):
    p = normalize_rel_path(rel_path)
    for key, _title, prefixes in SLICE_DEFS:
        if any(p.startswith(pref) for pref in prefixes):
            return key
    # Root config/docs (Cargo.toml, README.md, docs/ARCHITECTURE.md) pair with core slice.
    return "core"


def _truncate_block(text, cap, rel_path, total_lines=None):
    if len(text) <= cap:
        return text, False
    head = text[:cap]
    last_nl = head.rfind("\n")
    if last_nl > int(cap * 0.6):
        head = head[:last_nl]
    lines_note = f" ({total_lines} lines total)" if total_lines is not None else ""
    marker = (
        f"\n[... truncated {len(text) - len(head)} chars from {rel_path}{lines_note}; "
        f"use read_file only if needed for a suspected bug ...]"
    )
    return head + marker, True


def _line_count_label(workspace_root, rel_path):
    txt = _read_text_safe(os.path.join(workspace_root, rel_path))
    if txt is None:
        return "binary/unreadable"
    return f"{txt.count(chr(10)) + (1 if txt and not txt.endswith(chr(10)) else 0)} lines"


def build_initial_diff_packet(
    workspace_root,
    ref,
    slice_changed,
    slice_untracked,
    deleted_files=None,
    max_chars=36_000,
    per_file_cap=PER_FILE_DIFF_CAP,
):
    """Build a bounded inline diff packet for Step 1 reviewers; deleted files are 1-line summaries."""
    parts = []
    overflow = []
    used = 0

    if deleted_files:
        parts.append(
            "### Deleted files (diff bodies omitted to save tokens)\n"
            + "\n".join(f"- `{p}`" for p in deleted_files)
        )
        used = sum(len(x) for x in parts)

    for rel in slice_changed:
        remaining = max_chars - used
        if remaining < 500:
            overflow.append(f"`{rel}` ({_line_count_label(workspace_root, rel)})")
            continue
        rc, out, _ = _run_git(
            workspace_root,
            ["diff", "-U3", "--diff-filter=AMCR", ref, "--", rel],
        )
        diff_txt = out.decode("utf-8", errors="replace").strip() if rc == 0 else ""
        if not diff_txt:
            continue
        cap = min(per_file_cap, remaining - 80)
        body, _ = _truncate_block(diff_txt, cap, rel)
        block = f"### MODIFIED: `{rel}`\n```diff\n{body}\n```"
        if used + len(block) > max_chars and parts:
            overflow.append(f"`{rel}` ({_line_count_label(workspace_root, rel)})")
            continue
        parts.append(block)
        used += len(block) + 2

    for rel in slice_untracked:
        remaining = max_chars - used
        if remaining < 500:
            overflow.append(f"`{rel}` (untracked, {_line_count_label(workspace_root, rel)})")
            continue
        txt = _read_text_safe(os.path.join(workspace_root, rel))
        if txt is None:
            overflow.append(f"`{rel}` (untracked binary/unreadable)")
            continue
        total_lines = txt.count("\n") + (1 if txt and not txt.endswith("\n") else 0)
        cap = min(per_file_cap, remaining - 120)
        body, _ = _truncate_block(txt, cap, rel, total_lines=total_lines)
        block = f"### NEW FILE: `{rel}` ({total_lines} lines)\n```\n{body}\n```"
        if used + len(block) > max_chars and parts:
            overflow.append(f"`{rel}` (untracked, {total_lines} lines)")
            continue
        parts.append(block)
        used += len(block) + 2

    if overflow:
        parts.append(
            "### Overflow files omitted from inline packet (inspect via read_file only for concrete risks)\n"
            + "\n".join(f"- {item}" for item in overflow)
        )

    packet = "\n\n".join(parts)
    if len(packet) > max_chars + 1500:
        packet = packet[: max_chars + 1500] + "\n[... packet hard cap reached ...]"
    return packet, overflow


def snapshot_files(workspace_root, rel_paths):
    """Capture current UTF-8 text of relevant files right before Step 3 executes."""
    snap = {}
    for rel in sorted(set(normalize_rel_path(p, workspace_root) for p in rel_paths)):
        if is_noise_path(rel):
            continue
        abs_p = os.path.join(workspace_root, rel)
        if os.path.isfile(abs_p):
            txt = _read_text_safe(abs_p)
            if txt is not None:
                snap[rel] = txt
    return snap


def compute_incremental_fix_diff(workspace_root, ref, pre_snapshot, fixer_touched_files):
    """Compute exact unified diffs for ONLY the files changed during Step 3 (0 tokens)."""
    post_info = collect_initial_changes(workspace_root, ref=ref, filters=[])
    candidates = set(pre_snapshot.keys())
    candidates.update(post_info["changed_files"])
    candidates.update(post_info["untracked_files"])
    candidates.update(post_info["deleted_files"])
    for p in fixer_touched_files or []:
        np = normalize_rel_path(p, workspace_root)
        if np and not is_noise_path(np):
            candidates.add(np)

    changed_paths = []
    diffs_by_file = {}

    for rel in sorted(candidates):
        if is_noise_path(rel):
            continue
        abs_p = os.path.join(workspace_root, rel)
        if rel in pre_snapshot:
            before = pre_snapshot[rel]
        else:
            git_before = _git_show_text(workspace_root, ref, rel)
            before = git_before if git_before is not None else ""

        if os.path.isfile(abs_p):
            after = _read_text_safe(abs_p)
            if after is None:
                continue
        else:
            after = ""

        if before == after:
            continue

        udiff = "".join(
            difflib.unified_diff(
                before.splitlines(keepends=True),
                after.splitlines(keepends=True),
                fromfile=f"a/{rel}",
                tofile=f"b/{rel}",
                n=3,
            )
        ).strip()
        if udiff:
            changed_paths.append(rel)
            diffs_by_file[rel] = udiff

    return changed_paths, diffs_by_file


def build_incremental_packet(diffs_by_file, max_chars=36_000, per_file_cap=PER_FILE_DIFF_CAP):
    parts = []
    overflow = []
    used = 0
    for rel, udiff in diffs_by_file.items():
        remaining = max_chars - used
        if remaining < 500:
            overflow.append(f"`{rel}`")
            continue
        cap = min(per_file_cap, remaining - 80)
        body, _ = _truncate_block(udiff, cap, rel)
        block = f"### INCREMENTAL FIX DIFF: `{rel}`\n```diff\n{body}\n```"
        if used + len(block) > max_chars and parts:
            overflow.append(f"`{rel}`")
            continue
        parts.append(block)
        used += len(block) + 2
    if overflow:
        parts.append(
            "### Overflow incremental files (inspect via read_file if needed)\n"
            + "\n".join(f"- {item}" for item in overflow)
        )
    return "\n\n".join(parts), overflow


def parse_line_range(lines_str):
    nums = [int(n) for n in re.findall(r"\d+", str(lines_str or ""))]
    if not nums:
        return None, None
    start = min(nums)
    end = max(nums)
    if end < start:
        start, end = end, start
    return start, end


def extract_source_excerpt(workspace_root, rel_path, lines_str, pad=EXCERPT_PAD_LINES, max_lines=EXCERPT_MAX_LINES):
    """Return a numbered ±pad-line snippet for Step 2 fact-checking so `flash` needs few/no reads."""
    rel = normalize_rel_path(rel_path, workspace_root)
    abs_p = os.path.join(workspace_root, rel)
    if not os.path.isfile(abs_p):
        return f"[file not found: {rel}]"
    txt = _read_text_safe(abs_p)
    if txt is None:
        return f"[binary or unreadable: {rel}]"
    all_lines = txt.splitlines()
    if not all_lines:
        return "[empty file]"

    start, end = parse_line_range(lines_str)
    if start is None:
        s_idx, e_idx = 0, min(len(all_lines), max_lines)
    else:
        s_idx = max(0, start - 1 - pad)
        e_idx = min(len(all_lines), end + pad)
        if e_idx - s_idx > max_lines:
            # Center around start..end while staying strictly within `max_lines`.
            e_idx = min(len(all_lines), s_idx + max_lines)

    numbered = [f"{i + 1:4d}: {all_lines[i]}" for i in range(s_idx, e_idx)]
    header = f"lines {s_idx + 1}-{e_idx} of {len(all_lines)}"
    return f"({header})\n" + "\n".join(numbered)


def select_gate_commands(touched_paths):
    """Return minimal required verification commands for the paths touched in this round."""
    norm = [normalize_rel_path(p) for p in (touched_paths or [])]
    touches_shared_rust = any(
        p.startswith(("crates/lanremote-protocol/", "crates/lanremote-platform/", "crates/lanremote-core/"))
        or p == "Cargo.toml"
        for p in norm
    )
    touches_desktop = any(p.startswith("crates/lanremote-app/") for p in norm)
    touches_android_rust = any(p.startswith("crates/lanremote-android/") for p in norm)
    touches_android_app = any(p.startswith("android/") for p in norm)
    touches_scripts = any(p.startswith("scripts/") or p == "android/build-rust.sh" for p in norm)

    cmds = []
    if touches_shared_rust:
        cmds.append("cargo test --workspace && cargo clippy --workspace --all-targets")
    else:
        pkgs = []
        if touches_desktop:
            pkgs.append("lanremote-app")
        if touches_android_rust:
            pkgs.append("lanremote-android")
        if pkgs:
            pkg_flags = " ".join(f"-p {pkg}" for pkg in pkgs)
            cmds.append(f"cargo test {pkg_flags} && cargo clippy {pkg_flags} --all-targets")

    if touches_shared_rust or touches_desktop:
        cmds.append(
            'PATH="/opt/homebrew/opt/llvm/bin:$PATH" cargo xwin check --workspace --exclude lanremote-android --target x86_64-pc-windows-msvc'
        )
    if touches_shared_rust or touches_android_rust or touches_android_app:
        cmds.append(
            "./android/build-rust.sh && /Users/bai/software/gradle/gradle-8.13/bin/gradle -p android assembleDebug assembleRelease"
        )
    if touches_scripts:
        cmds.append("bash -n scripts/*.sh android/build-rust.sh")
    if not cmds:
        cmds.append("python3 -m py_compile <modified .py files>  # or targeted syntax check for non-Rust edits")
    return cmds


def plan_review_batches(slice_buckets, checklist_sections, is_incremental=False):
    """Skip empty slices and merge small scopes into 1 Reviewer agent to minimize cold starts."""
    non_empty = [(k, title, files) for k, title, files in slice_buckets if files]
    if not non_empty:
        return []
    total_files = sum(len(files) for _, _, files in non_empty)
    threshold = SMALL_INCREMENTAL_MERGE_THRESHOLD if is_incremental else SMALL_INITIAL_MERGE_THRESHOLD
    if len(non_empty) == 1 or total_files <= threshold:
        merged_title = " + ".join(title for _, title, _ in non_empty) if len(non_empty) > 1 else non_empty[0][1]
        merged_files = []
        merged_checks = []
        for k, _, files in non_empty:
            merged_files.extend(files)
            sec = checklist_sections.get(k)
            if sec:
                merged_checks.append(sec)
        return [("merged" if len(non_empty) > 1 else non_empty[0][0], merged_title, merged_files, "\n\n".join(merged_checks))]

    batches = []
    for k, title, files in non_empty:
        batches.append((k, title, files, checklist_sections.get(k, "")))
    return batches


def dedupe_suggested(items):
    seen = set()
    out = []
    for item in items:
        key = (
            normalize_rel_path(item.get("file", "")),
            str(item.get("lines", "")),
            str(item.get("title", "")).strip().lower(),
        )
        if key in seen:
            continue
        seen.add(key)
        out.append(item)
    return out


# ---------------------------------------------------------------------------
# Agent runners (with 429 exponential backoff and strict turn discipline)
# ---------------------------------------------------------------------------

async def run_agent_with_retry(prompt, schema, role, model=None, type_name="self", workspace="inherit"):
    """Run a workflow agent with exponential backoff on transient HTTP 429 / quota burst errors."""
    for attempt in range(4):
        try:
            kwargs = {
                "prompt": prompt,
                "schema": schema,
                "role": role if attempt == 0 else f"{role} (retry #{attempt})",
                "type_name": type_name,
                "workspace": workspace,
            }
            if model:
                kwargs["model"] = model
            return await agent(**kwargs)
        except BudgetExceeded:
            raise
        except Exception as exc:
            msg = str(exc)
            is_rate_limited = (
                "429" in msg
                or "ResourceExhausted" in msg
                or "RESOURCE_EXHAUSTED" in msg
            )
            if is_rate_limited and attempt < 3:
                wait_secs = 8 * (2 ** attempt)
                log(f"[rate-limit] {role} hit HTTP 429; backing off {wait_secs}s before retry #{attempt + 1}...")
                await asyncio.sleep(wait_secs)
                continue
            raise


async def run_review_step(round_label, batches_with_packets, fixed_ids_context=None):
    async def run_batch_reviewer(batch):
        slice_key, title, file_list, checklist_text, packet = batch
        files_summary = ", ".join(f"`{p}`" for p in file_list[:30])
        if len(file_list) > 30:
            files_summary += f" (+{len(file_list) - 30} more)"
        extra_ctx = ""
        if fixed_ids_context:
            extra_ctx = (
                "\nThis is an **incremental re-review** of ONLY the previous round's fixes "
                f"(fixed IDs: `{', '.join(fixed_ids_context)}`). Verify both that the fixes "
                "completely resolve the root causes and that no new regressions, races, or leaks were introduced.\n"
            )
        scope_line = f"User scope note: {scope_note}\n" if scope_note else ""
        prompt = f"""READ-ONLY ADVERSARIAL CODE REVIEW ({round_label} — {title}).
Do NOT edit, write, or delete files, and do NOT run `git commit` or `git push`.
{extra_ctx}{scope_line}
Files in this batch ({len(file_list)}): {files_summary}

## Domain Checklist (pre-inlined — do NOT re-read checklist file)
{checklist_text or "(Use standard correctness / readability / performance / security checklist.)"}

## Inline Diff / Code Packet
{packet}

## Rules & Turn Discipline (maximize accuracy per token)
1. Inspect the inline packet FIRST. Do NOT re-run `git diff` on files already shown in full.
2. Only call `read_file` when surrounding context is genuinely needed to verify a suspected bug or check a truncated/overflow file; batch ALL needed `read_file` calls in parallel (target <= 4 tool turns total).
3. Audit in strict priority order:
   (1) Correctness (edge cases, 64-bit sign-extension/overflow, FFI pointer bounds, lock ordering/concurrency/task & OS-thread cleanup, explicit error handling)
   (2) Readability (naming, single responsibility, English comments explaining *why*)
   (3) Performance (120Hz hot paths, no main-thread blocking IO)
   (4) Security (input validation, traversal, shell/XML/systemd escaping, TLS/auth redlines, no hardcoded secrets)
4. Classify strictly: `MUST_FIX` = reproducible defect/crash/UB/deadlock/race/leak/security/build failure; `SUGGESTED` = non-blocking polish. Cite exact `file` paths and `lines`.
5. You MUST call `finish` with the required schema (slice="{slice_key}").
"""
        return await run_agent_with_retry(
            prompt=prompt,
            schema=REVIEW_SLICE_SCHEMA,
            role=f"{round_label} Review: {title}",
            model=review_model,
            type_name="self",
            workspace="inherit",
        )

    # Sequential `pipeline` prevents burst HTTP 429 cancellations across multi-turn reviewers.
    return await pipeline(batches_with_packets, run_batch_reviewer)


async def run_verify_step(round_label, must_fix_candidates):
    enriched = []
    for item in must_fix_candidates:
        excerpt = extract_source_excerpt(WORKSPACE_ROOT, item.get("file", ""), item.get("lines", ""))
        enriched.append(
            f"### Candidate `{item.get('id')}` — {item.get('title')}\n"
            f"- File: `{item.get('file')}:{item.get('lines')}` ({item.get('category')})\n"
            f"- Claim: {item.get('claim')}\n"
            f"- Suggested fix: {item.get('suggested_fix')}\n"
            f"- Pre-extracted source excerpt:\n```\n{excerpt}\n```"
        )
    candidates_md = "\n\n".join(enriched)
    checklist_core = load_checklist_sections().get("core", "")
    prompt = f"""READ-ONLY SOURCE FACT-CHECKING ({round_label} — Step 2: Confirm MUST_FIX Candidates Only).
Do NOT edit, write, or delete any files.

Verify each candidate below against the REAL code right now. Pre-extracted ±{EXCERPT_PAD_LINES}-line excerpts are included to minimize tool turns; only call `read_file` (batched in 1-2 parallel turns) when you must inspect callers, callees, or SDK headers outside the excerpt.

## Core Invariants Reminder
{checklist_core}

## MUST_FIX Candidates to Verify ({len(must_fix_candidates)})
{candidates_md}

## Classification Rules
- `confirmed_must_fix`: genuine, reproducible correctness/concurrency/memory-safety/security/build defect right now (cite exact `root_cause_proof` lines and minimal `fix_plan`).
- `confirmed_suggested`: real but non-blocking polish/optimization (downgraded from MUST_FIX).
- `false_positives`: inaccurate claim, already-guarded path, or speculative non-issue (cite exact `reason_rejected` counter-evidence).
Never promote a false positive to `confirmed_must_fix`. Call `finish` when done.
"""
    return await run_agent_with_retry(
        prompt=prompt,
        schema=VERIFY_SCHEMA,
        role=f"{round_label} Fact-Check ({len(must_fix_candidates)} MUST_FIX)",
        model=verify_model,
        type_name="self",
        workspace="inherit",
    )


async def run_fix_step(round_label, confirmed_must_fix):
    bugs_json = json.dumps(confirmed_must_fix, ensure_ascii=False, indent=2)
    touched_guess = [b.get("file", "") for b in confirmed_must_fix]
    gate_cmds = select_gate_commands(touched_guess)
    gates_md = "\n".join(f"- `{cmd}`" for cmd in gate_cmds)
    prompt = f"""ROOT-CAUSE FIX & TARGETED GATE VERIFICATION ({round_label} — Step 3).

Fix ONLY these source-confirmed `MUST_FIX` defects:
```json
{bugs_json}
```

Strict engineering rules:
1. Read only the target sections and fix root causes cleanly with minimal blast radius; do NOT refactor unrelated code or add hacky try/catch band-aids.
2. Code comments must be in English explaining *why*.
3. Add or update targeted unit/E2E regression tests where appropriate.
4. NEVER run `git commit` or `git push`.
5. NEVER modify `~/Library/Application Support/com.lanremote.LANRemote/config.json`.
6. Run the minimal required verification gates below (recompute/expand only if you edit additional crates) and fix any errors before calling `finish`:
{gates_md}
"""
    return await run_agent_with_retry(
        prompt=prompt,
        schema=FIX_SCHEMA,
        role=f"{round_label} Fix & Verify Gates",
        model=fix_model,
        type_name="self",
        workspace="inherit",
    )


# ---------------------------------------------------------------------------
# Main 4-step iterative loop (hard-capped at 5 rounds + token budget)
# ---------------------------------------------------------------------------

run_state = {
    "status": "RUNNING",
    "rounds_history": [],
    "remaining_must_fix": [],
    "suggested_improvements": [],
    "highlights": [],
}


def _build_initial_batches(checklist_sections):
    changes = collect_initial_changes(WORKSPACE_ROOT, ref=base_ref, filters=path_filters)
    if changes["skipped_noise"]:
        log(f"[diff] Skipped {len(changes['skipped_noise'])} noise/binary/lock file(s).")
    if changes["deleted_files"]:
        log(f"[diff] Omitted diff bodies for {len(changes['deleted_files'])} deleted file(s).")

    by_slice_changed = {k: [] for k, _, _ in SLICE_DEFS}
    by_slice_untracked = {k: [] for k, _, _ in SLICE_DEFS}
    for rel in changes["changed_files"]:
        by_slice_changed[classify_slice(rel)].append(rel)
    for rel in changes["untracked_files"]:
        by_slice_untracked[classify_slice(rel)].append(rel)

    slice_buckets = [
        (k, title, by_slice_changed[k] + by_slice_untracked[k])
        for k, title, _ in SLICE_DEFS
    ]
    planned = plan_review_batches(slice_buckets, checklist_sections, is_incremental=False)
    batches_with_packets = []
    for idx, (s_key, title, file_list, checklist_text) in enumerate(planned):
        f_set = set(file_list)
        s_changed = [p for p in changes["changed_files"] if p in f_set]
        s_untracked = [p for p in changes["untracked_files"] if p in f_set]
        deleted_for_batch = changes["deleted_files"] if idx == 0 else []
        packet, overflow = build_initial_diff_packet(
            WORKSPACE_ROOT,
            base_ref,
            s_changed,
            s_untracked,
            deleted_files=deleted_for_batch,
            max_chars=max_diff_chars_per_slice,
        )
        if overflow:
            log(f"[diff] Batch '{title}' overflowed inline cap: {len(overflow)} file(s) listed as pointers.")
        batches_with_packets.append((s_key, title, file_list, checklist_text, packet))
    return changes, batches_with_packets


def _build_incremental_batches(inc_paths, inc_diffs, checklist_sections):
    by_slice = {k: [] for k, _, _ in SLICE_DEFS}
    for rel in inc_paths:
        by_slice[classify_slice(rel)].append(rel)
    slice_buckets = [(k, title, by_slice[k]) for k, title, _ in SLICE_DEFS]
    planned = plan_review_batches(slice_buckets, checklist_sections, is_incremental=True)
    batches_with_packets = []
    for s_key, title, file_list, checklist_text in planned:
        sub_diffs = {p: inc_diffs[p] for p in file_list if p in inc_diffs}
        packet, _ = build_incremental_packet(sub_diffs, max_chars=max_diff_chars_per_slice)
        batches_with_packets.append((s_key, title, file_list, checklist_text, packet))
    return batches_with_packets


async def _review_and_verify_round(round_label, batches, fixed_ids_context=None):
    phase(f"{round_label} · Step 1: Review Code")
    slice_reports = await run_review_step(round_label, batches, fixed_ids_context=fixed_ids_context)
    all_candidates = []
    highlights = []
    for rep in slice_reports:
        all_candidates.extend(rep.get("findings") or [])
        highlights.extend(rep.get("highlights") or [])
    if highlights:
        run_state["highlights"] = highlights

    must_candidates = [f for f in all_candidates if f.get("severity") == "MUST_FIX"]
    sug_candidates = [f for f in all_candidates if f.get("severity") != "MUST_FIX"]
    log(
        f"[{round_label}] Step 1 reported {len(all_candidates)} finding(s): "
        f"{len(must_candidates)} MUST_FIX candidate(s), {len(sug_candidates)} SUGGESTED."
    )

    if not must_candidates:
        # Skip Step 2 completely when zero MUST_FIX candidates exist (0 tokens).
        sug_merged = dedupe_suggested(
            [
                {
                    "id": s.get("id", ""),
                    "file": s.get("file", ""),
                    "lines": s.get("lines", ""),
                    "title": s.get("title", ""),
                    "note": s.get("claim", ""),
                }
                for s in sug_candidates
            ]
        )
        run_state["suggested_improvements"] = sug_merged
        log(f"[{round_label}] Skipping Step 2 (0 MUST_FIX candidates) — converged cleanly!")
        return len(all_candidates), [], sug_merged, []

    phase(f"{round_label} · Step 2: Fact-Check {len(must_candidates)} MUST_FIX")
    verified = await run_verify_step(round_label, must_candidates)
    confirmed_must = verified.get("confirmed_must_fix") or []
    downgraded_sug = verified.get("confirmed_suggested") or []
    false_pos = verified.get("false_positives") or []
    sug_merged = dedupe_suggested(
        downgraded_sug
        + [
            {
                "id": s.get("id", ""),
                "file": s.get("file", ""),
                "lines": s.get("lines", ""),
                "title": s.get("title", ""),
                "note": s.get("claim", ""),
            }
            for s in sug_candidates
        ]
    )
    run_state["suggested_improvements"] = sug_merged
    log(
        f"[{round_label}] Step 2 verified: {len(confirmed_must)} MUST-FIX, "
        f"{len(downgraded_sug)} downgraded SUGGESTED, {len(false_pos)} FALSE-POSITIVE rejected."
    )
    return len(all_candidates), confirmed_must, sug_merged, false_pos


async def run_loop(scope):
    checklist_sections = load_checklist_sections(CHECKLIST_PATH)
    init_changes, current_batches = _build_initial_batches(checklist_sections)
    if not current_batches:
        run_state["status"] = "CONVERGED"
        log("[init] No reviewable code changes found after noise filtering.")
        return {
            **run_state,
            "rounds_executed": 0,
            "max_rounds": max_rounds,
            "tokens_used": tokens_used(scope),
        }

    tracked_pool = set(init_changes["changed_files"]) | set(init_changes["untracked_files"])
    fixed_ids_prev = None
    converged = False

    for round_idx in range(1, max_rounds + 1):
        r_label = f"Round {round_idx}/{max_rounds}"
        total_cand, confirmed_must, confirmed_sug, false_pos = await _review_and_verify_round(
            r_label,
            current_batches,
            fixed_ids_context=fixed_ids_prev,
        )

        if not confirmed_must:
            run_state["rounds_history"].append(
                {
                    "round": round_idx,
                    "scope_files": sum(len(b[2]) for b in current_batches),
                    "candidates": total_cand,
                    "confirmed_must_fix": 0,
                    "confirmed_suggested": len(confirmed_sug),
                    "false_positives": len(false_pos),
                    "fixed": 0,
                    "all_gates_passed": True,
                }
            )
            converged = True
            run_state["remaining_must_fix"] = []
            break

        # Snapshot current text of all dirty/bug files right before Step 3 for exact incremental diffing.
        snapshot_paths = set(tracked_pool)
        snapshot_paths.update(normalize_rel_path(b.get("file", "")) for b in confirmed_must)
        pre_snap = snapshot_files(WORKSPACE_ROOT, snapshot_paths)

        phase(f"{r_label} · Step 3: Fix Confirmed Issues & Run Targeted Gates")
        fix_report = await run_fix_step(r_label, confirmed_must)
        fixed_ids = fix_report.get("fixed_ids") or []
        fixer_touched = fix_report.get("touched_files") or []
        gates_ok = bool(fix_report.get("all_gates_passed"))
        log(
            f"[{r_label}] Step 3 fixed {len(fixed_ids)} issue(s) across "
            f"{len(fixer_touched)} file(s); gates_ok={gates_ok}."
        )

        inc_paths, inc_diffs = compute_incremental_fix_diff(
            WORKSPACE_ROOT,
            base_ref,
            pre_snap,
            fixer_touched,
        )
        tracked_pool.update(inc_paths)

        run_state["rounds_history"].append(
            {
                "round": round_idx,
                "scope_files": sum(len(b[2]) for b in current_batches),
                "candidates": total_cand,
                "confirmed_must_fix": len(confirmed_must),
                "confirmed_suggested": len(confirmed_sug),
                "false_positives": len(false_pos),
                "fixed": len(fixed_ids),
                "touched_files": inc_paths or fixer_touched,
                "all_gates_passed": gates_ok,
                "fix_notes": fix_report.get("notes", ""),
            }
        )

        if not gates_ok:
            run_state["remaining_must_fix"] = confirmed_must
            log(f"[{r_label}] Verification gate failed; stopping loop for inspection.")
            break

        if not inc_paths:
            converged = True
            run_state["remaining_must_fix"] = []
            log(f"[{r_label}] No effective incremental diff after Step 3; stopping.")
            break

        next_batches = _build_incremental_batches(inc_paths, inc_diffs, checklist_sections)
        fixed_ids_prev = fixed_ids

        if round_idx == max_rounds:
            phase(f"Post-Round {max_rounds} · Final Read-Only Incremental Audit")
            _, final_must, _, _ = await _review_and_verify_round(
                "Final-Check",
                next_batches,
                fixed_ids_context=fixed_ids_prev,
            )
            run_state["remaining_must_fix"] = final_must
            converged = len(final_must) == 0
            log(
                f"[Final-Check] Cap ({max_rounds} rounds) reached; "
                f"converged={converged}, remaining_must_fix={len(final_must)}."
            )
        else:
            log(f"[{r_label}] Round {round_idx + 1} will incrementally review {len(inc_paths)} modified file(s).")
            current_batches = next_batches

    run_state["status"] = "CONVERGED" if converged else "STOPPED_WITH_REMAINING_ISSUES"
    return {
        **run_state,
        "rounds_executed": len(run_state["rounds_history"]),
        "max_rounds": max_rounds,
        "tokens_used": tokens_used(scope),
    }


async def main():
    try:
        summary = await with_budget(
            run_loop,
            max_tokens=max_tokens,
            max_agents=30,
            max_seconds=3600,
        )
        print(json.dumps(summary, ensure_ascii=False, indent=2))
    except BudgetExceeded as exc:
        log(f"Workflow stopped by safety budget: {exc}")
        run_state["status"] = "BUDGET_EXCEEDED"
        print(
            json.dumps(
                {
                    **run_state,
                    "rounds_executed": len(run_state["rounds_history"]),
                    "max_rounds": max_rounds,
                    "error": str(exc),
                    "tokens_used": tokens_used(),
                },
                ensure_ascii=False,
                indent=2,
            )
        )


await main()
