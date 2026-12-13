/**
 * 睡眠历史修正（2026-12 作息漂移事故修复）——一次性脚本，可重复执行。
 *
 * 背景：作息漂移到「凌晨 5–6 点睡、中午起」后，状态机把 sleep_end 记成「长时间静默后
 * 第一个活动时刻」，产生 11–16h 的膨胀段。这些脏记录把睡眠先验带推到 08:30–19:00，
 * 再经 resolveSunsetAnchor 混搭「配置起点 + 学习终点」撑成 12.5h 的 T0 保护带。
 *
 * 为什么不用 reconcileSleepDay：它的识别阈值 0.8 含 0.3 权重的**个人先验**，
 * 而先验正是被这些脏记录污染的——用它会形成循环依赖。实测在 12-10 上把 6.5h
 * 真实睡眠（灭屏 100% / 零交互）切成 2h，因为 06:00–08:30 缺先验分数只有 0.62。
 *
 * 本脚本改用**纯物理证据**判定，完全不读先验：
 *   睡眠 slot := 手机灭屏占比 ≥ DARK_MIN 且 真实交互占比 ≤ INTERACTION_MAX
 *   连续 slot（允许 GAP_SLOTS 个空隙）合并，取最长段作为主睡眠。
 * 只修正「记录的时长 / 识别时长 超容忍比」的行；未膨胀的行原样保留。
 *
 * 运行：cd apps/web
 *   pnpm tsx scripts/reconcile-sleep-history.ts                  # dry-run
 *   pnpm tsx scripts/reconcile-sleep-history.ts --apply          # 实写
 *   pnpm tsx scripts/reconcile-sleep-history.ts --days 45        # 回溯天数（默认 30）
 */
import { loadEnvFile } from 'node:process'
import { fileURLToPath } from 'node:url'
import path from 'node:path'
try {
  loadEnvFile(path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../.env'))
} catch { /* .env 不存在时忽略 */ }

import { eq, gte } from 'drizzle-orm'
import { circadianLogs } from '@anchor/db'
import type { Db } from '@anchor/db'
import { initDb } from '../lib/db'
import { initSunsetConfig } from '../lib/sunset/config'
import { getUserDateStr } from '../lib/time/user-time'
import { detectPhysicalSleepSegment } from '../lib/sleep/physical'
import { updateSleepMetrics } from '../lib/circadian/sleep'
import { buildSleepPrior, predictSleepWindow, resolveSunsetAnchor } from '../lib/sleep/pattern'

const APPLY = process.argv.includes('--apply')
const daysArgIdx = process.argv.indexOf('--days')
const DAYS = daysArgIdx >= 0 ? Number(process.argv[daysArgIdx + 1]) || 30 : 30

/** 记录时长 / 物理识别时长 超过该比值才修正（2 = 允许一倍误差） */
const DURATION_RATIO_TOLERANCE = 2

const fmt = (s: number | null | undefined) =>
  s == null
    ? 'NULL'
    : new Date(s * 1000).toLocaleString('zh-CN', {
        timeZone: process.env.ANCHOR_TZ ?? 'Asia/Shanghai',
        hour12: false,
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
      })

const fmtMin = (m: number) =>
  `${String(Math.floor(m / 60) % 24).padStart(2, '0')}:${String(Math.round(m) % 60).padStart(2, '0')}`

function main(): void {
  const db = initDb()
  initSunsetConfig(db)

  const nowMs = Date.now()
  const cutoff = getUserDateStr(nowMs - DAYS * 24 * 60 * 60 * 1000)

  console.log(`\n═══ 睡眠历史修正 ${APPLY ? '(实写)' : '(dry-run)'} · 回溯 ${DAYS} 天（≥ ${cutoff}）═══\n`)

  const bandBefore = predictSleepWindow(db, nowMs)
  const anchorBefore = resolveSunsetAnchor(db, nowMs, bandBefore)
  console.log(
    `[修复前] 学习带 ${fmtMin(bandBefore.startMinutes)}–${fmtMin(bandBefore.endMinutes)}` +
    ` · T0 带 ${fmtMin(anchorBefore.startMinutes)}–${fmtMin(anchorBefore.endMinutes)}`,
  )

  const rows = db
    .select()
    .from(circadianLogs)
    .where(gte(circadianLogs.date, cutoff))
    .all()
    .filter(r => r.sleep_start != null && r.sleep_end != null && r.sleep_end > r.sleep_start)
    .sort((a, b) => a.date.localeCompare(b.date))

  console.log(`\n有完整睡眠记录的行：${rows.length} 条\n`)

  let fixed = 0
  let kept = 0
  let noEvidence = 0

  for (const r of rows) {
    const recStart = r.sleep_start!
    const recEnd = r.sleep_end!
    const recDur = recEnd - recStart
    const seg = detectPhysicalSleepSegment(db, r.date)

    if (!seg) {
      noEvidence++
      console.log(`[skip] ${r.date} 记录 ${fmt(recStart)}–${fmt(recEnd)}（${(recDur / 3600).toFixed(1)}h）：无物理睡眠证据，保守保留`)
      continue
    }

    const segDur = seg.endS - seg.startS
    const ratio = segDur > 0 ? recDur / segDur : Infinity
    const line =
      `${r.date} 记录 ${fmt(recStart)}–${fmt(recEnd)}（${(recDur / 3600).toFixed(1)}h）` +
      ` / 物理识别 ${fmt(seg.startS)}–${fmt(seg.endS)}（${(segDur / 3600).toFixed(1)}h，${seg.slotCount} slot）`

    if (ratio <= DURATION_RATIO_TOLERANCE) {
      kept++
      console.log(`[ok]   ${line}：时长比 ${ratio.toFixed(2)}，保留`)
      continue
    }

    fixed++
    console.log(`[fix]  ${line}：时长比 ${ratio.toFixed(2)} 超限 → 按物理证据修正`)
    if (APPLY) {
      db.update(circadianLogs)
        .set({ sleep_start: seg.startS, sleep_end: seg.endS, sleep_reconciled_at: Math.floor(nowMs / 1000) })
        .where(eq(circadianLogs.date, r.date))
        .run()
      updateSleepMetrics(db, r.date)
    }
  }

  const bandAfter = predictSleepWindow(db, nowMs)
  const anchorAfter = resolveSunsetAnchor(db, nowMs, bandAfter)
  console.log(
    `\n[修复后] 学习带 ${fmtMin(bandAfter.startMinutes)}–${fmtMin(bandAfter.endMinutes)}` +
    ` · T0 带 ${fmtMin(anchorAfter.startMinutes)}–${fmtMin(anchorAfter.endMinutes)}`,
  )
  const spanBefore = (anchorBefore.endMinutes - anchorBefore.startMinutes + 24 * 60) % (24 * 60)
  const spanAfter = (anchorAfter.endMinutes - anchorAfter.startMinutes + 24 * 60) % (24 * 60)
  console.log(`T0 保护带跨度：${(spanBefore / 60).toFixed(1)}h → ${(spanAfter / 60).toFixed(1)}h`)

  console.log(`\n统计：${rows.length} 天 · 修正 ${fixed} · 保留 ${kept} · 无证据跳过 ${noEvidence}`)
  console.log(APPLY ? '\n已写库。建议重启服务器让先验与配置缓存重新加载。\n' : '\n这是 dry-run，未写库。确认后加 --apply。\n')
}

export { buildSleepPrior }

main()
