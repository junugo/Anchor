// status.ts 单测：状态文件解析、running 存活折算、仓库根定位。
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import test, { after } from 'node:test'
import {
  STALE_RUNNING_MS,
  evaluateUpdateProgress,
  getRepoRoot,
  getStatusFilePath,
  isProcessAlive,
  parseUpdateStatus,
  readUpdateProgress,
  resolveUpdateScript,
  type UpdateStatus,
} from './status'
import { cleanupDir, tempDbPath } from '@/lib/testUtils'

const RUNNING: UpdateStatus = {
  state: 'running',
  stage: 'build',
  fromTag: 'v2.0.0',
  toTag: 'v2.1.0',
  startedAt: 1_800_000_000,
  updatedAt: 1_800_000_100,
  finishedAt: null,
  message: '正在构建…',
  pid: 4242,
  log: '.anchor-update.log',
}

test('parseUpdateStatus：合法 JSON 正常解析', () => {
  const parsed = parseUpdateStatus(JSON.stringify(RUNNING))
  assert.deepEqual(parsed, RUNNING)
})

test('parseUpdateStatus：空/非法 JSON/未知 state 一律返回 null', () => {
  assert.equal(parseUpdateStatus(null), null)
  assert.equal(parseUpdateStatus(''), null)
  assert.equal(parseUpdateStatus('{'), null)
  assert.equal(parseUpdateStatus('null'), null)
  assert.equal(parseUpdateStatus(JSON.stringify({ state: 'weird' })), null)
})

test('parseUpdateStatus：缺省字段被归一（不抛错）', () => {
  const parsed = parseUpdateStatus(JSON.stringify({ state: 'success' }))
  assert.ok(parsed)
  assert.equal(parsed.state, 'success')
  assert.equal(parsed.fromTag, null)
  assert.equal(parsed.pid, null)
  assert.equal(parsed.message, '')
  assert.equal(parsed.updatedAt, 0)
})

test('evaluateUpdateProgress：无状态 → idle', () => {
  const p = evaluateUpdateProgress(null, { nowMs: 0, isAlive: false })
  assert.equal(p.state, 'idle')
  assert.equal(p.running, false)
})

test('evaluateUpdateProgress：running 且进程存活且在窗口内 → running=true', () => {
  const p = evaluateUpdateProgress(RUNNING, {
    nowMs: RUNNING.updatedAt * 1000 + 1000,
    isAlive: true,
  })
  assert.equal(p.running, true)
  assert.equal(p.state, 'running')
  assert.equal(p.stage, 'build')
})

test('evaluateUpdateProgress：进程已退出 → 降级 failed，不再转圈', () => {
  const p = evaluateUpdateProgress(RUNNING, {
    nowMs: RUNNING.updatedAt * 1000 + 1000,
    isAlive: false,
  })
  assert.equal(p.running, false)
  assert.equal(p.state, 'failed')
  assert.match(p.message, /\.anchor-update\.log/)
})

test('evaluateUpdateProgress：超过容忍窗口即使 pid 存活也判 failed', () => {
  const p = evaluateUpdateProgress(RUNNING, {
    nowMs: RUNNING.updatedAt * 1000 + STALE_RUNNING_MS + 1,
    isAlive: true,
  })
  assert.equal(p.state, 'failed')
})

test('evaluateUpdateProgress：终态不走存活判定', () => {
  const failed = evaluateUpdateProgress({ ...RUNNING, state: 'failed', finishedAt: 1 }, {
    nowMs: 0,
    isAlive: false,
  })
  assert.equal(failed.state, 'failed')
  assert.equal(failed.running, false)

  const success = evaluateUpdateProgress(
    { ...RUNNING, state: 'success', stage: 'done', message: '已更新到 v2.1.0', finishedAt: 1 },
    { nowMs: 0, isAlive: false },
  )
  assert.equal(success.state, 'success')
  assert.equal(success.toTag, 'v2.1.0')
})

test('isProcessAlive：当前进程为 true，非法 pid 为 false', () => {
  assert.equal(isProcessAlive(process.pid), true)
  assert.equal(isProcessAlive(null), false)
  assert.equal(isProcessAlive(0), false)
  assert.equal(isProcessAlive(-1), false)
})

test('getRepoRoot 定位到 monorepo 根（含 scripts/update.sh）', () => {
  const root = getRepoRoot()
  assert.ok(fs.existsSync(path.join(root, 'pnpm-workspace.yaml')), `根目录应含 pnpm-workspace.yaml：${root}`)
  assert.ok(resolveUpdateScript(root), '应能定位 scripts/update.sh')
  assert.equal(path.basename(getStatusFilePath(root)), '.anchor-update-status.json')
})

// ── 文件读取分支 ─────────────────────────────────────────────────────────────
const { dir } = tempDbPath('update-status')

after(() => cleanupDir(dir))

test('readUpdateProgress：文件缺失 → idle', () => {
  const p = readUpdateProgress(dir)
  assert.equal(p.state, 'idle')
})

test('readUpdateProgress：读取真实文件并折算 running', () => {
  const now = Math.floor(Date.now() / 1000)
  const status: UpdateStatus = { ...RUNNING, pid: process.pid, updatedAt: now }
  fs.writeFileSync(path.join(dir, '.anchor-update-status.json'), JSON.stringify(status))
  const p = readUpdateProgress(dir, now * 1000)
  assert.equal(p.running, true)
  assert.equal(p.state, 'running')
})

test('readUpdateProgress：损坏文件 → idle（静默降级）', () => {
  fs.writeFileSync(path.join(dir, '.anchor-update-status.json'), '{not json')
  const p = readUpdateProgress(dir)
  assert.equal(p.state, 'idle')
})