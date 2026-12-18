// /review 回归测试：
// 1) /api/review 受 guard 保护，匿名 401，带 anchor_session Cookie 返回 200 复盘数据
// 2) ReviewPage 为客户端组件，首屏渲染加载态不抛错（不再在 SSR 阶段无凭证自请求 /api/review）
import assert from 'node:assert/strict'
import test, { after } from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { IncomingMessage } from 'http'
import { Socket } from 'net'
import { closeDb } from '@anchor/db'
import { cleanupDir, tempDbPath } from './testUtils'
import { getDb } from '@/lib/db'
import { createSession } from './auth/session'
import { SESSION_COOKIE } from './auth/request'
import { guardRequest } from './auth/guard'

const { dir, dbPath } = tempDbPath('review-page')
process.env.ANCHOR_DB_PATH = dbPath
delete process.env.ANCHOR_AI_API_KEY

const { GET: getReview } = await import('../app/api/review/route')
const { default: ReviewPage } = await import('../app/(main)/review/page')

after(() => {
  closeDb(getDb())
  cleanupDir(dir)
})

test('/api/review：未认证被 guard 拦截 401，携带会话 Cookie 返回 200 数据', async () => {
  const anonReq = new IncomingMessage(new Socket())
  anonReq.url = '/api/review'
  anonReq.headers = {}
  let status = 0
  const blocked = guardRequest(anonReq, {
    writeHead(code) { status = code },
    end() {},
  })
  assert.equal(blocked, false)
  assert.equal(status, 401)

  const db = getDb()
  const token = createSession(db)
  const authedReq = new IncomingMessage(new Socket())
  authedReq.url = '/api/review'
  authedReq.headers = { cookie: `${SESSION_COOKIE}=${encodeURIComponent(token)}` }
  assert.equal(guardRequest(authedReq, { writeHead() {}, end() {} }), true)

  const res = await getReview()
  assert.equal(res.status, 200)
  const data = await res.json()
  assert.ok(data.weekRange.start)
  assert.ok(data.weekRange.end)
  assert.ok(Array.isArray(data.trends))
  assert.ok(Array.isArray(data.dissociationHistory))
  assert.ok(Array.isArray(data.conversationSummaries))
  assert.ok('workPeak' in data.peakHours)
  assert.ok('sleepPattern' in data.userMemory)
})

test('ReviewPage：客户端组件首屏渲染加载态，不在服务端抛错', () => {
  const html = renderToStaticMarkup(React.createElement(ReviewPage))
  assert.match(html, /本周复盘/)
  assert.match(html, /加载中…/)
})
