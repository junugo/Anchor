// banner.ts 单测：横幅显隐判定、阶段文案、触发按钮可用性。
import assert from 'node:assert/strict'
import test from 'node:test'
import {
  bannerText,
  canTriggerUpdate,
  shouldReloadAfterUpdate,
  shouldShowBanner,
  stageLabel,
  type BannerProgress,
} from './banner'

const IDLE: BannerProgress = {
  running: false,
  state: 'idle',
  stage: '',
  message: '',
  toTag: null,
}

const RUNNING: BannerProgress = {
  running: true,
  state: 'running',
  stage: 'build',
  message: '正在构建…',
  toTag: 'v2.1.0',
}

const FAILED: BannerProgress = {
  running: false,
  state: 'failed',
  stage: 'build',
  message: '更新失败（阶段：build），详见 .anchor-update.log',
  toTag: 'v2.1.0',
}

test('shouldShowBanner：有新版且未关闭 → 显示', () => {
  assert.equal(
    shouldShowBanner({ updateAvailable: true, progress: IDLE, dismissed: false, current: '2.0.0' }),
    true,
  )
})

test('shouldShowBanner：有新版但已关闭 → 不显示', () => {
  assert.equal(
    shouldShowBanner({ updateAvailable: true, progress: IDLE, dismissed: true, current: '2.0.0' }),
    false,
  )
})

test('shouldShowBanner：无新版也可能显示——进行中', () => {
  assert.equal(
    shouldShowBanner({ updateAvailable: false, progress: RUNNING, dismissed: true, current: '2.0.0' }),
    true,
  )
})

test('shouldShowBanner：无新版也可能显示——失败（即使已关闭）', () => {
  assert.equal(
    shouldShowBanner({ updateAvailable: false, progress: FAILED, dismissed: true, current: '2.0.0' }),
    true,
  )
})

test('shouldShowBanner：成功态仅在运行版本尚未跟上时显示', () => {
  const success: BannerProgress = { ...IDLE, state: 'success', toTag: 'v2.1.0', stage: 'done' }
  assert.equal(
    shouldShowBanner({ updateAvailable: false, progress: success, dismissed: false, current: '2.0.0' }),
    true,
  )
  // 重启后 current 已是新版本 → 不再显示（避免长期占位）
  assert.equal(
    shouldShowBanner({ updateAvailable: false, progress: success, dismissed: false, current: '2.1.0' }),
    false,
  )
})

test('shouldShowBanner：全静止且无新版 → 不显示', () => {
  assert.equal(
    shouldShowBanner({ updateAvailable: false, progress: IDLE, dismissed: false, current: '2.1.0' }),
    false,
  )
})

test('stageLabel：已知阶段中文化，未知回退「更新中」', () => {
  assert.equal(stageLabel('build'), '构建中')
  assert.equal(stageLabel('restart'), '重启服务')
  assert.equal(stageLabel('unknown-stage'), '更新中')
})

test('bannerText：四种形态文案', () => {
  assert.match(
    bannerText({ current: '2.0.0', latest: 'v2.1.0', updateAvailable: true, progress: IDLE }),
    /发现新版本 v2\.1\.0/,
  )
  assert.match(
    bannerText({ current: '2.0.0', latest: 'v2.1.0', updateAvailable: true, progress: RUNNING }),
    /正在构建中/,
  )
  assert.match(
    bannerText({ current: '2.0.0', latest: null, updateAvailable: false, progress: FAILED }),
    /更新失败/,
  )
  const success: BannerProgress = { ...IDLE, state: 'success', toTag: 'v2.1.0' }
  assert.match(
    bannerText({ current: '2.0.0', latest: null, updateAvailable: false, progress: success }),
    /已更新到 v2\.1\.0/,
  )
})

test('canTriggerUpdate：运行中禁用；有新版或失败可点；全静止禁用', () => {
  assert.equal(canTriggerUpdate({ updateAvailable: true, progress: RUNNING }), false)
  assert.equal(canTriggerUpdate({ updateAvailable: true, progress: IDLE }), true)
  assert.equal(canTriggerUpdate({ updateAvailable: false, progress: FAILED }), true)
  assert.equal(canTriggerUpdate({ updateAvailable: false, progress: IDLE }), false)
})

test('shouldReloadAfterUpdate：仅当成功且运行版本尚未跟上时刷新', () => {
  const success: BannerProgress = { ...IDLE, state: 'success', toTag: 'v2.1.0' }
  // 更新完成、web 尚未重启 → 刷新拿新版本
  assert.equal(shouldReloadAfterUpdate(success, '2.0.0'), true)
  // 重启后版本已一致 → 状态文件里的 success 残留不再触发（防无限循环刷新）
  assert.equal(shouldReloadAfterUpdate(success, '2.1.0'), false)
  assert.equal(shouldReloadAfterUpdate(success, 'v2.1.0'), false)
  // 无状态 / 失败 / 无 toTag → 不刷新
  assert.equal(shouldReloadAfterUpdate(IDLE, '2.0.0'), false)
  assert.equal(shouldReloadAfterUpdate(FAILED, '2.0.0'), false)
  assert.equal(shouldReloadAfterUpdate({ ...IDLE, state: 'success', toTag: null }, '2.0.0'), false)
  // 「已是最新」的空更新（fromTag == toTag）→ 版本一致，不刷新
  const noopSuccess: BannerProgress = { ...IDLE, state: 'success', toTag: 'v2.1.0', message: '已是最新版本' }
  assert.equal(shouldReloadAfterUpdate(noopSuccess, '2.1.0'), false)
})