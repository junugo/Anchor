#!/usr/bin/env bash
# 安装 / 卸载 Anchor 服务器更新定时任务（幂等，可重复执行）
#
# 用法：
#   bash scripts/install-update-cron.sh            # 安装：每 6 小时检查一次
#   bash scripts/install-update-cron.sh --hourly   # 安装：每小时
#   bash scripts/install-update-cron.sh --daily    # 安装：每天 04:17
#   bash scripts/install-update-cron.sh --remove   # 卸载
#
# 说明：
# - 更新脚本自己判断「已是最新」并立即退出，因此定时触发几乎不产生开销；
#   真正有新版时才安装依赖 + 构建 + 重启。
# - cron 的 PATH 通常不含 nodejs 目录（宝塔 / nvm 场景尤其如此），这里显式写入。
# - 用 crontab 的标记行管理，重复安装不会产生重复条目。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MARK="# anchor-server-auto-update"
LOG_DIR="${ANCHOR_CRON_LOG_DIR:-$REPO_ROOT}"

MODE="6h"
for arg in "$@"; do
  case "$arg" in
    --hourly) MODE="hourly" ;;
    --daily) MODE="daily" ;;
    --remove) MODE="remove" ;;
    --help|-h)
      sed -n '2,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *) echo "未知参数：$arg（可用：--hourly / --daily / --remove）" >&2; exit 2 ;;
  esac
done

case "$MODE" in
  hourly) SCHEDULE="17 * * * *" ;;
  daily) SCHEDULE="17 4 * * *" ;;
  *) SCHEDULE="17 */6 * * *" ;;
esac

# ── 卸载：移除所有带标记的行 ───────────────────────────────────────────────────
remove_entries() {
  local existing
  existing="$(crontab -l 2>/dev/null || true)"
  local filtered
  filtered="$(printf '%s\n' "$existing" | grep -vF "$MARK" || true)"
  if [ "$filtered" = "$existing" ]; then
    echo "未发现 Anchor 更新定时任务，无需卸载。"
    return 0
  fi
  printf '%s\n' "$filtered" | crontab -
  echo "已移除 Anchor 更新定时任务。"
}

if [ "$MODE" = "remove" ]; then
  remove_entries
  exit 0
fi

# ── 探测 PATH：cron 环境极简，必须显式带上 node / pm2 所在目录 ────────────────
NODE_DIR="$(dirname "$(command -v node 2>/dev/null || echo /usr/bin/node)")"
PM2_DIR="$(dirname "$(command -v pm2 2>/dev/null || echo /usr/bin/pm2)")"
# node 与 pm2 常在同一目录（nvm / 宝塔 / volta），去重避免 PATH 里出现重复项
CRON_PATH=""
for d in "$NODE_DIR" "$PM2_DIR" /usr/local/sbin /usr/local/bin /usr/sbin /usr/bin /sbin /bin; do
  case ":$CRON_PATH:" in
    *":$d:"*) ;;  # 已存在，跳过
    *) CRON_PATH="${CRON_PATH:+$CRON_PATH:}$d" ;;
  esac
done

if ! command -v node >/dev/null 2>&1; then
  echo "⚠ 当前 shell 找不到 node；若 node 装在特殊位置，请用 ANCHOR_CRON_PATH 手动指定 PATH。" >&2
fi

CRON_PATH="${ANCHOR_CRON_PATH:-$CRON_PATH}"
CRON_LINE="$SCHEDULE cd $REPO_ROOT && PATH=$CRON_PATH bash scripts/update.sh >> $LOG_DIR/.anchor-update.log 2>&1 $MARK"

# ── 幂等安装：先清旧条目再追加 ────────────────────────────────────────────────
existing="$(crontab -l 2>/dev/null || true)"
filtered="$(printf '%s\n' "$existing" | grep -vF "$MARK" || true)"
{
  printf '%s\n' "$filtered" | sed '/^$/d'
  printf '%s\n' "$CRON_LINE"
} | crontab -

echo "已安装 Anchor 更新定时任务："
echo "  $CRON_LINE"
echo ""
echo "验证：crontab -l | grep anchor-server-auto-update"
echo "卸载：bash scripts/install-update-cron.sh --remove"
echo "立即手动试跑：bash scripts/update.sh --check"