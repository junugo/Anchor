#!/usr/bin/env bash
# Anchor 服务器一键更新：解析最新 release tag → 就地检出 → 安装依赖 → 只构建 web → 重启
#
# 用法：
#   bash scripts/update.sh           # 正常更新（已是最新则直接退出）
#   bash scripts/update.sh --force   # 强制重建当前 tag
#   bash scripts/update.sh --check   # 只报告是否有新版，不改动任何文件
#
# 设计要点：
# - 生产目录可能不是 git 检出（历史上是上传部署）。本脚本就地 git init 接管，
#   未跟踪文件（.env / node_modules / .next）全部保留，不会被误删。
# - 只构建 apps/web：chrome-ext / vscode-ext 是客户端产物，服务器用不到。
# - 机器上没有 pnpm 时自动用 npx 拉起 packageManager 指定的版本。
# - 运行状态写入 .anchor-update-status.json（dashboard 横幅轮询），日志追加到
#   .anchor-update.log，成功版本写入 .anchor-update-build-ok。
# - 本脚本不做数据库操作；更新前建议先 checkpoint 并备份 SQLite 文件。
set -euo pipefail

# 自我隔离：本脚本所在目录会在第 5 步被 git checkout 覆盖，而 tag 里的 scripts/update.sh
# 可能是旧版（历史上就存在旧流程），一旦覆盖正在执行的脚本，bash 会按旧字节继续解析剩余
# 部分——表现为更新中途跑成旧逻辑。因此第一次进入时把自身复制到临时目录重新执行。
# REPO_ROOT 通过环境变量传给副本（副本位于 /tmp，无法由自身路径推导）。
if [ -z "${ANCHOR_UPDATE_SELF_COPIED:-}" ]; then
  ANCHOR_UPDATE_REPO_ROOT_RESOLVED="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  _self_copy="$(mktemp -t anchor-update.XXXXXX.sh)"
  cp "$ANCHOR_UPDATE_REPO_ROOT_RESOLVED/scripts/update.sh" "$_self_copy"
  chmod +x "$_self_copy"
  ANCHOR_UPDATE_SELF_COPIED=1 ANCHOR_UPDATE_REPO_ROOT_RESOLVED="$ANCHOR_UPDATE_REPO_ROOT_RESOLVED" \
    exec bash "$_self_copy" "$@"
fi

REPO_ROOT="${ANCHOR_UPDATE_REPO_ROOT_RESOLVED:?仓库根未传递}"
cd "$REPO_ROOT"

REMOTE_URL="${ANCHOR_REPO_URL:-https://github.com/junugo/Anchor.git}"
PM2_APP="${ANCHOR_PM2_APP:-anchor}"
MARKER_FILE=".anchor-update-build-ok"
STATUS_FILE=".anchor-update-status.json"
LOG_FILE=".anchor-update.log"
LOCK_FILE=".anchor-update.lock"

FORCE=0
CHECK_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --force) FORCE=1 ;;
    --check) CHECK_ONLY=1 ;;
    *) echo "未知参数：$arg（可用：--force / --check）" >&2; exit 2 ;;
  esac
done

if ! command -v node >/dev/null 2>&1; then
  echo "未找到 node，无法解析版本/写状态。请把 node 加入 PATH（例如 /www/server/nodejs/vX/bin）。" >&2
  exit 1
fi

# 交互式运行同时输出到终端；cron / 后台调用只写文件
if [ -t 1 ]; then
  exec > >(tee -a "$LOG_FILE") 2>&1
else
  exec >> "$LOG_FILE" 2>&1
fi

FROM_TAG=""
TO_TAG=""
STARTED_AT="$(date +%s)"
STAGE="init"

echo ""
echo "===== $(date '+%Y-%m-%d %H:%M:%S') 开始更新（$REPO_ROOT）====="

# 状态文件由 node 写，保证 JSON 合法（node 是本脚本的硬依赖）
status() {
  local state="$1" msg="${2:-}" terminal="${3:-0}"
  ST_STATE="$state" ST_STAGE="$STAGE" ST_FROM="$FROM_TAG" ST_TO="$TO_TAG" \
  ST_STARTED="$STARTED_AT" ST_FINISHED="$(date +%s)" ST_MSG="$msg" ST_TERMINAL="$terminal" \
  ST_PATH="$STATUS_FILE" \
  node -e '
    const fs = require("fs");
    const p = process.env.ST_PATH;
    const payload = {
      state: process.env.ST_STATE,
      stage: process.env.ST_STAGE,
      fromTag: process.env.ST_FROM || null,
      toTag: process.env.ST_TO || null,
      startedAt: Number(process.env.ST_STARTED) || null,
      updatedAt: Number(process.env.ST_FINISHED),
      finishedAt: process.env.ST_TERMINAL === "1" ? Number(process.env.ST_FINISHED) : null,
      message: process.env.ST_MSG || "",
      log: ".anchor-update.log",
    };
    fs.writeFileSync(p + ".tmp", JSON.stringify(payload, null, 2));
    fs.renameSync(p + ".tmp", p);
  ' || true
}

# 失败提示：set -e 中止前触发（$? 为该命令退出码）
fail_hint() {
  local code=$?
  [ "$code" -eq 0 ] && return 0
  local failed_stage="$STAGE"
  echo "" >&2
  echo "⚠ 更新中断（阶段：$failed_stage）：检出可能已切到 ${TO_TAG:-?}，但构建/重启未完成，服务仍在运行旧版本。" >&2
  echo "  修复问题后重跑本脚本即可继续；或手工执行：pnpm install && pnpm --filter apps-web build && pm2 restart $PM2_APP" >&2
  echo "  如需回退：git checkout ${FROM_TAG:-<原 tag>}" >&2
  STAGE="$failed_stage"
  status failed "更新失败（阶段：$failed_stage），详见 .anchor-update.log" 1
  exit "$code"
}
trap fail_hint ERR

# ── 并发保护：cron 与横幅点击可能同时触发 ─────────────────────────────────────
# --check 是只读操作，不抢锁；flock 不可用时降级为无锁（重复更新由 git 检出本身幂等兜底）
acquire_lock() {
  if ! command -v flock >/dev/null 2>&1; then
    echo "提示：未找到 flock，跳过并发保护（本机重复更新时应避免同时运行）。"
    return 0
  fi
  exec 9>"$LOCK_FILE"
  if ! flock -n 9; then
    echo "已有更新进程在运行，本次跳过。"
    return 1
  fi
  return 0
}

# ── 1. 解析远端最新 tag ───────────────────────────────────────────────────────
STAGE="resolve"
echo "[1/7] 解析最新 release tag…"
TO_TAG="$(node -e '
  const url = "https://api.github.com/repos/junugo/Anchor/releases/latest";
  fetch(url, {
    headers: { "User-Agent": "Anchor-Update", Accept: "application/vnd.github+json" },
    signal: AbortSignal.timeout(15000),
  })
    .then(r => (r.ok ? r.json() : null))
    .then(j => { if (j && typeof j.tag_name === "string") process.stdout.write(j.tag_name) })
    .catch(() => {});
' 2>/dev/null || true)"

if [ -z "$TO_TAG" ]; then
  echo "GitHub API 不可用，回退 git ls-remote…"
  TO_TAG="$(git ls-remote --tags --refs "$REMOTE_URL" 2>/dev/null \
    | awk -F/ '{print $NF}' \
    | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' \
    | sort -V | tail -1 || true)"
fi
if [ -z "$TO_TAG" ]; then
  echo "无法解析最新版本（网络不可用？），退出。" >&2
  status failed "无法解析最新版本，请检查网络" 1
  trap - ERR
  exit 1
fi
echo "最新 tag：$TO_TAG"

# ── 2. 判断当前版本 ───────────────────────────────────────────────────────────
STAGE="check"
echo "[2/7] 检查当前版本…"
FROM_TAG="$(cat "$MARKER_FILE" 2>/dev/null || true)"
[ -n "$FROM_TAG" ] || FROM_TAG="$(git describe --tags --exact-match 2>/dev/null || echo "")"
echo "当前版本：${FROM_TAG:-未知（首次部署 / 非 tag 检出）}"

if [ "$CHECK_ONLY" = "1" ]; then
  if [ "$FROM_TAG" = "$TO_TAG" ]; then
    echo "已是最新版本（$TO_TAG）。"
  else
    echo "发现新版本：${FROM_TAG:-未知} → $TO_TAG"
  fi
  trap - ERR
  exit 0
fi

if [ "$FROM_TAG" = "$TO_TAG" ] && [ "$FORCE" = "0" ]; then
  echo "已是最新版本（$TO_TAG），无需更新。"
  STAGE="idle"
  status success "已是最新版本" 1
  trap - ERR
  exit 0
fi

# 确认要动工之后才抢锁（--check 与「已是最新」都不占用锁）
if ! acquire_lock; then
  trap - ERR
  exit 0
fi

# ── 3. 确保 git 检出（就地接管上传部署的目录）────────────────────────────────
STAGE="bootstrap"
echo "[3/7] 检查 git 检出…"
if ! git rev-parse --git-dir >/dev/null 2>&1; then
  echo "当前目录不是 git 仓库，就地初始化（未跟踪文件保留不动）…"
  git init -q
fi
if ! git remote get-url origin >/dev/null 2>&1; then
  git remote add origin "$REMOTE_URL"
elif [ "$(git remote get-url origin)" != "$REMOTE_URL" ]; then
  git remote set-url origin "$REMOTE_URL"
fi

STAGE="fetch"
echo "[4/7] 拉取 tag…"
# 部分 VPS 到 github.com 的 HTTP/2 连接会被中间设备中途掐断
# （GnuTLS recv error -110 / TLS connection was non-properly terminated），
# 表现为 ls-remote 能通、fetch 传 pack 时失败。HTTP/1.1 实测稳定，故固定使用，
# 并在失败时重试三次（网络抖动）。
FETCH_OK=0
for attempt in 1 2 3; do
  if git -c http.version=HTTP/1.1 fetch --tags --force origin '+refs/heads/*:refs/remotes/origin/*'; then
    FETCH_OK=1
    break
  fi
  echo "git fetch 第 $attempt 次失败，$([ "$attempt" -lt 3 ] && echo '重试…' || echo '放弃。')"
  [ "$attempt" -lt 3 ] && sleep 5
done
if [ "$FETCH_OK" != "1" ]; then
  echo "git fetch 失败：请检查服务器到 github.com 的网络（可尝试设置 HTTPS 代理后重跑）。" >&2
  exit 1
fi

# ── 4. 就地检出目标 tag ───────────────────────────────────────────────────────
STAGE="checkout"
echo "[5/7] 检出 $TO_TAG…"
git checkout -f -B anchor-deploy "$TO_TAG"
# 检出后先移除标记：只有本次 install+build+restart 全部成功才重新写入
rm -f "$MARKER_FILE"

# ── 5. 依赖与构建 ─────────────────────────────────────────────────────────────
STAGE="install"
status running "正在安装依赖…"
echo "[6/7] 安装依赖并构建（只构建 apps/web）…"

# pnpm 选择顺序：环境变量 > 系统 pnpm > corepack > npx 拉起 packageManager 版本
PNPM_CMD=()
if [ -n "${ANCHOR_PNPM_BIN:-}" ]; then
  read -r -a PNPM_CMD <<< "$ANCHOR_PNPM_BIN"
elif command -v pnpm >/dev/null 2>&1; then
  PNPM_CMD=(pnpm)
elif command -v corepack >/dev/null 2>&1; then
  corepack enable >/dev/null 2>&1 || true
  if command -v pnpm >/dev/null 2>&1; then
    PNPM_CMD=(pnpm)
  fi
fi
if [ "${#PNPM_CMD[@]}" -eq 0 ]; then
  PKG_MANAGER="$(node -p 'require("./package.json").packageManager || "pnpm@10"' 2>/dev/null || echo 'pnpm@10')"
  echo "未找到 pnpm / corepack，改用 npx 拉起 ${PKG_MANAGER}…"
  PNPM_CMD=(npx --yes "$PKG_MANAGER")
fi

"${PNPM_CMD[@]}" install --frozen-lockfile

# 构建与否取决于运行模式：
# - 生产模式（NODE_ENV=production）需要先 next build，否则 next start 无产物可用。
# - 开发模式（pm2 用 tsx 直接跑 server.ts 且未设 NODE_ENV）由 Next 按需编译，
#   构建纯属浪费，还会引入构建失败风险，因此跳过。
# 探测优先级：ENV_FILE 显式声明 > PM2 守护进程（pm2 jlist） > /proc/<pid>/environ
#   > 已有生产构建产物（apps/web/.next/BUILD_ID） > 当前 shell 环境变量。
# 实测 `pm2 env <app>` 在 cron 风格的极简 shell 里会报 "Modules with id ... not found"，
# 而宝塔等面板的安全策略又会拦截读取 /proc/<pid>/environ（Permission denied）。
# 若只依赖 /proc，会把生产模式误判为开发模式而跳过 next build，导致代码已检出但 .next
# 仍是旧构建（如 /api/version 仍返回旧版本号）。
# pm2 jlist 走本地 RPC 读取 pm2_env.NODE_ENV，不受 /proc 权限限制；
# Next 开发模式不生成 BUILD_ID，存在该文件说明此前跑的是生产构建，宁可重建也不能留旧产物。
detect_service_node_env() {
  local v
  if [ -n "${ENV_FILE:-}" ] && [ -f "$ENV_FILE" ]; then
    v="$(grep -E '^NODE_ENV=' "$ENV_FILE" 2>/dev/null | head -1 | cut -d= -f2- | tr -d '\"'\'' ' || true)"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return
    fi
  fi

  # 1. 优先询问 PM2 守护进程（按 PM2_APP 精确匹配，与第 7 步 restart 的目标一致）
  if command -v pm2 >/dev/null 2>&1; then
    v="$(pm2 jlist 2>/dev/null | PM2_APP_NAME="$PM2_APP" node -e '
      let s = "";
      process.stdin.on("data", (d) => { s += d });
      process.stdin.on("end", () => {
        try {
          const app = JSON.parse(s).find((p) => p && p.name === process.env.PM2_APP_NAME);
          const v = app && app.pm2_env && app.pm2_env.NODE_ENV;
          if (v) process.stdout.write(String(v));
        } catch {}
      });
    ' 2>/dev/null || true)"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return
    fi
  fi

  # 2. 回退读运行中进程的真实环境：pm2 用 tsx 跑 apps/web/server.ts，按 cwd 匹配避免抓到 update.sh 自己
  local pid
  for pid in $(pgrep -f 'apps/web/server\.ts|server\.ts' 2>/dev/null || true); do
    [ "$pid" = "$$" ] && continue
    local pid_cwd
    pid_cwd="$(readlink -f "/proc/$pid/cwd" 2>/dev/null || true)"
    case "$pid_cwd" in
      */apps/web) ;;
      *) continue ;;
    esac
    v="$(tr '\0' '\n' < "/proc/$pid/environ" 2>/dev/null | grep -E '^NODE_ENV=' | head -1 | cut -d= -f2- || true)"
    if [ -n "$v" ]; then
      printf '%s' "$v"
      return
    fi
  done

  # 3. 环境变量与 /proc 均不可知时，若已存在生产构建产物则按生产模式重建，避免静默沿用旧 .next
  if [ -z "${NODE_ENV:-}" ] && [ -f "apps/web/.next/BUILD_ID" ]; then
    printf 'production'
    return
  fi
  printf '%s' "${NODE_ENV:-}"
}

SERVICE_NODE_ENV="$(detect_service_node_env)"

if [ "$SERVICE_NODE_ENV" = "production" ]; then
  STAGE="build"
  status running "正在构建…"
  "${PNPM_CMD[@]}" --filter apps-web build
else
  echo "服务以开发模式运行（NODE_ENV=${SERVICE_NODE_ENV:-未设置}），Next 按需编译，跳过 next build。"
  STAGE="build"
  status running "跳过构建（开发模式）"
fi

# ── 6. 重启服务 ───────────────────────────────────────────────────────────────
STAGE="restart"
echo "[7/7] 重启服务（pm2 $PM2_APP）…"
if ! command -v pm2 >/dev/null 2>&1; then
  echo "未找到 pm2。若用其他方式托管，请自行重启（进程名约定：$PM2_APP）。" >&2
  exit 1
fi
pm2 restart "$PM2_APP"

echo "$TO_TAG" > "$MARKER_FILE"
STAGE="done"
status success "已更新到 $TO_TAG" 1

# ── 7. .env 新键提示 ─────────────────────────────────────────────────────────
if [ -f apps/web/.env ] && [ -f apps/web/.env.example ]; then
  MISSING_KEYS="$(comm -23 \
    <(grep -oE '^ANCHOR_[A-Z_]+' apps/web/.env.example | sort -u) \
    <(grep -oE '^ANCHOR_[A-Z_]+' apps/web/.env | sort -u) || true)"
  if [ -n "$MISSING_KEYS" ]; then
    echo ""
    echo "提示：apps/web/.env 缺少新键：${MISSING_KEYS//$'\n'/、}（参考 apps/web/.env.example）"
  fi
fi

trap - ERR
echo "===== $(date '+%Y-%m-%d %H:%M:%S') 更新完成：${FROM_TAG:-未知} → $TO_TAG ====="