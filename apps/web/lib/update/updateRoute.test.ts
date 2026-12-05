// /api/update 路由测试：GET 三态 + progress 字段；POST 触发更新三态。
// 使用临时 DB 走完 setup→login 拿到会话；checker 的外部依赖（GitHub fetch）以全局 fetch mock 替代，
// 更新脚本的启动以 injectLaunchForTest 替身替代（不真的 spawn 构建）。
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import test, { after, before } from 'node:test'
import { closeDb } from '@anchor/db'
import { cleanupDir, tempDbPath } from '@/lib/testUtils'
import { getDb } from '@/lib/db'
import { SESSION_COOKIE } from '@/lib/auth/request'
import { resetReleaseCache } from '@/lib/update/checker'
import { injectLaunchForTest } from '@/lib/update/runner'
import { SERVER_VERSION } from '@/lib/server-version'

const { dir, dbPath } = tempDbPath('update-route')
process.env.ANCHOR_DB_PATH = dbPath
// 把更新状态文件重定向到临时目录，避免读写真实仓库根
process.env.ANCHOR_UPDATE_REPO_ROOT = dir

const { POST: setup } = await import('../../app/api/setup/route')
const { POST: login } = await import('../../app/api/login/route')
const { GET: update, POST: startUpdate } = await import('../../app/api/update/route')

let token = ''

const STATUS_FILE = path.join(dir, '.anchor-update-status.json')

function writeStatus(status: Record<string, unknown>) {
  fs.writeFileSync(STATUS_FILE, JSON.stringify(status))
}

function clearStatus() {
  fs.rmSync(STATUS_FILE, { force: true })
}

function mockGitHubRelease(tagName: string | null) {
  ;(globalThis as { fetch: unknown }).fetch = async () => {
    if (tagName === null) throw new DOMException('network down', 'AbortError')
    return new Response(
      JSON.stringify({
        tag_name: tagName,
        html_url: `https://github.com/junugo/Anchor/releases/tag/${tagName}`,
        published_at: '2026-11-01T00:00:00Z',
        body: 'release notes',
      }),
      { status: 200 },
    )
  }
}

async function authedGet() {
  const res = await update(
    new Request('http://localhost/api/update', {
      headers: { cookie: `${SESSION_COOKIE}=${encodeURIComponent(token)}` },
    }) as never,
  )
  return res
}

async function authedPost(body?: unknown) {
  return startUpdate(
    new Request('http://localhost/api/update', {
      method: 'POST',
      headers: {
        cookie: `${SESSION_COOKIE}=${encodeURIComponent(token)}`,
        'content-type': 'application/json',
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    }) as never,
  )
}

before(async () => {
  await setup(
    new Request('http://localhost/api/setup', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ password: 'test-password-123' }),
    }),
  )
  const res = await login(
    new Request('http://localhost/api/login', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ password: 'test-password-123' }),
    }),
  )
  const h = res.headers as Headers & { getSetCookie?: () => string[] }
  const cookie = (typeof h.getSetCookie === 'function' ? h.getSetCookie() : [res.headers.get('set-cookie')!])
    .find((c) => c!.startsWith(`${SESSION_COOKIE}=`))!
  token = decodeURIComponent(cookie.split(';')[0].split('=')[1])
})

after(() => {
  injectLaunchForTest(null)
  delete process.env.ANCHOR_UPDATE_REPO_ROOT
  closeDb(getDb())
  cleanupDir(dir)
})

test('未认证 → 401', async () => {
  resetReleaseCache()
  const res = await update(new Request('http://localhost/api/update') as never)
  assert.equal(res.status, 401)
})

test('有新版：updateAvailable=true 且返回 latest/htmlUrl/publishedAt', async () => {
  resetReleaseCache()
  mockGitHubRelease('v9.9.9')
  const res = await authedGet()
  assert.equal(res.status, 200)
  const body = await res.json()
  assert.equal(body.current, SERVER_VERSION)
  assert.equal(body.latest, 'v9.9.9')
  assert.equal(body.htmlUrl, 'https://github.com/junugo/Anchor/releases/tag/v9.9.9')
  assert.equal(body.publishedAt, '2026-11-01T00:00:00Z')
  assert.equal(body.updateAvailable, true)
})

test('无新版：latest 有值但 updateAvailable=false', async () => {
  resetReleaseCache()
  mockGitHubRelease(`v${SERVER_VERSION}`) // 与 SERVER_VERSION 相等（仅差 v 前缀）
  const res = await authedGet()
  const body = await res.json()
  assert.equal(body.latest, `v${SERVER_VERSION}`)
  assert.equal(body.updateAvailable, false)
})

test('检查失败：latest=null 且 updateAvailable=false（静默）', async () => {
  resetReleaseCache()
  mockGitHubRelease(null)
  const res = await authedGet()
  const body = await res.json()
  assert.equal(body.latest, null)
  assert.equal(body.htmlUrl, null)
  assert.equal(body.publishedAt, null)
  assert.equal(body.updateAvailable, false)
})

// ── progress 字段 ────────────────────────────────────────────────────────────
test('GET progress：状态文件缺失 → idle', async () => {
  resetReleaseCache()
  mockGitHubRelease('v9.9.9')
  clearStatus()
  const body = await (await authedGet()).json()
  assert.equal(body.progress.state, 'idle')
  assert.equal(body.progress.running, false)
})

test('GET progress：running 且 pid 存活 → running=true（横幅据此轮询）', async () => {
  resetReleaseCache()
  mockGitHubRelease('v9.9.9')
  const now = Math.floor(Date.now() / 1000)
  writeStatus({
    state: 'running',
    stage: 'build',
    fromTag: 'v2.0.0',
    toTag: 'v9.9.9',
    startedAt: now,
    updatedAt: now,
    finishedAt: null,
    message: '正在构建…',
    pid: process.pid, // 用当前测试进程假装脚本存活
    log: '.anchor-update.log',
  })
  const body = await (await authedGet()).json()
  assert.equal(body.progress.running, true)
  assert.equal(body.progress.stage, 'build')
  clearStatus()
})

test('GET progress：running 但进程已退出 → 降级 failed（不永久转圈）', async () => {
  resetReleaseCache()
  mockGitHubRelease('v9.9.9')
  const now = Math.floor(Date.now() / 1000)
  writeStatus({
    state: 'running',
    stage: 'build',
    fromTag: 'v2.0.0',
    toTag: 'v9.9.9',
    startedAt: now,
    updatedAt: now,
    finishedAt: null,
    message: '正在构建…',
    pid: 999_999_999, // 几乎不可能存在
    log: '.anchor-update.log',
  })
  const body = await (await authedGet()).json()
  assert.equal(body.progress.running, false)
  assert.equal(body.progress.state, 'failed')
  clearStatus()
})

// ── POST 触发 ────────────────────────────────────────────────────────────────
test('POST 未认证 → 401', async () => {
  const res = await startUpdate(new Request('http://localhost/api/update', { method: 'POST' }) as never)
  assert.equal(res.status, 401)
})

test('POST 已有更新在跑 → 409，且不启动新进程', async () => {
  const now = Math.floor(Date.now() / 1000)
  writeStatus({
    state: 'running',
    stage: 'build',
    fromTag: 'v2.0.0',
    toTag: 'v9.9.9',
    startedAt: now,
    updatedAt: now,
    finishedAt: null,
    message: '正在构建…',
    pid: process.pid,
    log: '.anchor-update.log',
  })
  let launched = false
  injectLaunchForTest(() => {
    launched = true
    return { ok: true, pid: 123 }
  })
  const res = await authedPost({ force: false })
  assert.equal(res.status, 409)
  assert.equal(launched, false)
  const body = await res.json()
  assert.equal(body.progress.running, true)
  clearStatus()
})

test('POST 正常 → 202，并把 force 透传给启动器', async () => {
  clearStatus()
  const calls: Array<{ force?: boolean }> = []
  injectLaunchForTest((opts) => {
    calls.push({ force: opts.force })
    return { ok: true, pid: 4321 }
  })
  const res = await authedPost({ force: true })
  assert.equal(res.status, 202)
  const body = await res.json()
  assert.equal(body.started, true)
  assert.equal(body.pid, 4321)
  assert.equal(body.progress.running, true)
  assert.deepEqual(calls, [{ force: true }])
})

test('POST 无请求体 → 按普通更新（force=false）', async () => {
  clearStatus()
  const calls: Array<{ force?: boolean }> = []
  injectLaunchForTest((opts) => {
    calls.push({ force: opts.force })
    return { ok: true, pid: 1 }
  })
  const res = await authedPost()
  assert.equal(res.status, 202)
  assert.deepEqual(calls, [{ force: false }])
})

test('POST 启动失败 → 500 并带错误信息', async () => {
  clearStatus()
  injectLaunchForTest(() => ({ ok: false, error: '未找到 scripts/update.sh' }))
  const res = await authedPost({})
  assert.equal(res.status, 500)
  const body = await res.json()
  assert.match(body.error, /update\.sh/)
})
