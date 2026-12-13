import type { Db } from '@anchor/db'
import { computeDayFeatures, SLOT_SECONDS } from './slots'
import { userZonedTimeToUtc } from '../time/user-time'

/**
 * 物理证据睡眠识别（离线对账专用，不读个人先验）。
 *
 * 为什么不用 scoreSlots：它的分数含 0.3 权重的 personal prior，而 prior 正是由
 * 待清洗的记录学出来的——对账时用它形成循环依赖。实测（2026-12）：12-10 真实
 * 睡眠 06:00–12:00（灭屏 100%、零交互），但因 06:00–08:30 缺先验分数只有 0.62，
 * 低于 0.8 阈值，一段 6h 的睡眠被切到只剩 2h。离线对账必须只看物理信号。
 *
 * 判定：slot 灭屏占比 ≥ DARK_MIN 且真实交互占比 ≤ INTERACTION_MAX 视为睡眠 slot；
 * 连续 slot（允许 GAP_SLOTS 空隙）合并成段，取最长段为主睡眠。
 */

/** 睡眠 slot 判定：灭屏占比下限 */
export const PHYSICAL_DARK_MIN = 0.8
/** 睡眠 slot 判定：真实交互占比上限 */
export const PHYSICAL_INTERACTION_MAX = 0.1
/** 允许的清醒空隙 slot 数（起身看一眼手机不切段） */
export const PHYSICAL_GAP_SLOTS = 1
/** 识别段最短 slot 数：短于此不下结论 */
export const PHYSICAL_MIN_SLOTS = 3

export interface PhysicalSleepSegment {
  startS: number
  endS: number
  slotCount: number
}

/**
 * 在某个睡眠日窗口（本地 12:00 起 24h）上识别主睡眠段。
 * 无手机亮灭屏数据、或段太短时返回 null（调用方应保守保留原记录）。
 */
export function detectPhysicalSleepSegment(db: Db, sleepDate: string): PhysicalSleepSegment | null {
  const windowStartS = userZonedTimeToUtc(sleepDate, 12 * 60)
  const features = computeDayFeatures(db, windowStartS)
  if (!features.hasPhoneData) return null

  const asleep = features.slots.map(
    s => (s.phoneDarkRatio ?? 0) >= PHYSICAL_DARK_MIN && s.interactionRatio <= PHYSICAL_INTERACTION_MAX,
  )

  const segments: PhysicalSleepSegment[] = []
  let runStart: number | null = null
  let gap = 0
  const flush = (endIdx: number) => {
    if (runStart == null) return
    const count = endIdx - runStart + 1
    if (count >= PHYSICAL_MIN_SLOTS) {
      segments.push({
        startS: windowStartS + runStart * SLOT_SECONDS,
        endS: windowStartS + (endIdx + 1) * SLOT_SECONDS,
        slotCount: count,
      })
    }
    runStart = null
    gap = 0
  }
  for (let i = 0; i < asleep.length; i++) {
    if (asleep[i]) {
      if (runStart == null) runStart = i
      gap = 0
    } else if (runStart != null) {
      gap++
      if (gap > PHYSICAL_GAP_SLOTS) flush(i - gap)
    }
  }
  flush(asleep.length - 1 - gap)

  if (segments.length === 0) return null
  return segments.reduce((a, b) => (b.slotCount > a.slotCount ? b : a))
}
