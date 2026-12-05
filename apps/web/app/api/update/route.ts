// /api/update — 服务器更新检查与触发（需 session）
//
// GET  返回 { current, latest, htmlUrl, publishedAt, updateAvailable, progress }
//      latest 为 null（检查失败）时 updateAvailable=false，前端静默不显示横幅。
// POST 触发更新脚本（后台 detached 运行，立即返回）；已有进程在跑时返回 409。
//      构建结束会重启 web 进程，因此响应发出后前端需轮询 GET 的 progress 字段。
import { NextRequest, NextResponse } from 'next/server'
import { SERVER_VERSION } from '@/lib/server-version'
import { requireSession } from '@/lib/auth/request'
import { checkLatestRelease, isNewerVersion } from '@/lib/update/checker'
import { readUpdateProgress } from '@/lib/update/status'
import { launchUpdateScript } from '@/lib/update/runner'

export async function GET(req: NextRequest) {
  const session = requireSession(req)
  if (!session) {
    return NextResponse.json({ error: '未认证' }, { status: 401 })
  }

  const release = await checkLatestRelease()
  return NextResponse.json({
    current: SERVER_VERSION,
    latest: release?.tagName ?? null,
    htmlUrl: release?.htmlUrl ?? null,
    publishedAt: release?.publishedAt ?? null,
    updateAvailable: release ? isNewerVersion(release.tagName, SERVER_VERSION) : false,
    progress: readUpdateProgress(),
  })
}

export async function POST(req: NextRequest) {
  const session = requireSession(req)
  if (!session) {
    return NextResponse.json({ error: '未认证' }, { status: 401 })
  }

  // 并发保护：脚本内部也有 flock，这里先挡一层给出友好响应
  const progress = readUpdateProgress()
  if (progress.running) {
    return NextResponse.json({ error: '已有更新正在进行', progress }, { status: 409 })
  }

  // force：允许在没有新版时也重建（修复上一次中断的构建）
  let force = false
  try {
    const body = await req.json()
    force = body?.force === true
  } catch {
    force = false // 无请求体按普通更新处理
  }

  const launched = launchUpdateScript({ force })
  if (!launched.ok) {
    return NextResponse.json({ error: launched.error }, { status: 500 })
  }

  // 脚本写完状态文件前有短暂窗口，回读可能仍是旧状态；前端会轮询，直接返回已启动即可
  return NextResponse.json(
    {
      started: true,
      pid: launched.pid,
      progress: { ...progress, running: true, state: 'running', message: '更新已启动…' },
    },
    { status: 202 },
  )
}