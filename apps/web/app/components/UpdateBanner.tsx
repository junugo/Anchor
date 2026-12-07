'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { ArrowUpCircle, Loader2, RefreshCw, X } from 'lucide-react'
import {
  bannerText,
  canTriggerUpdate,
  shouldReloadAfterUpdate,
  shouldShowBanner,
  type BannerProgress,
} from '@/lib/update/banner'

interface UpdateInfo {
  current: string
  latest: string | null
  htmlUrl: string | null
  publishedAt: string | null
  updateAvailable: boolean
  progress: BannerProgress
}

const DISMISS_KEY = 'anchor-update-banner-dismissed'
/** 更新运行中：轮询间隔（构建期间后端不断写入阶段，故取 3s） */
const POLL_RUNNING_MS = 3000
/** 更新已结束：慢速轮询几次，等 web 进程重启回来取到新版本号 */
const POLL_SETTLE_MS = 5000

/**
 * UpdateBanner — dashboard 顶部更新横幅。
 *
 * 四种形态：
 * - 发现新版本：琥珀色，「更新」按钮 + 「发布页」链接
 * - 更新进行中：转圈图标 + 当前阶段，3s 轮询；服务重启期间请求失败静默
 * - 更新成功：绿色，1.5s 后整页刷新拿新版本号
 * - 更新失败：红色，可点「重试」
 */
export function UpdateBanner() {
  const [info, setInfo] = useState<UpdateInfo | null>(null)
  const [dismissed, setDismissed] = useState(false)
  const [starting, setStarting] = useState(false)
  const [errorText, setErrorText] = useState('')
  const [reloadedOnce, setReloadedOnce] = useState(false)
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const cancelledRef = useRef(false)

  const clearTimer = () => {
    if (timerRef.current) {
      clearTimeout(timerRef.current)
      timerRef.current = null
    }
  }

  /** 拉一次状态；返回「是否仍在跑」（供决定继续轮询） */
  const fetchOnce = useCallback(async (): Promise<boolean> => {
    try {
      const res = await fetch('/api/update', { cache: 'no-store' })
      if (!res.ok) return false
      const data: UpdateInfo = await res.json()
      if (cancelledRef.current) return false
      setInfo(data)
      return data.progress.running
    } catch {
      return false // 服务重启期间请求必然失败，静默
    }
  }, [])

  /**
   * 轮询：运行中用快间隔；一旦转入终态，再按慢间隔确认几次
   * （web 重启后旧页面拿到的仍是旧进程响应，需等新进程接管）。
   */
  const schedulePoll = useCallback(
    (delay: number, remaining: number) => {
      clearTimer()
      if (remaining <= 0 || cancelledRef.current) return
      timerRef.current = setTimeout(async () => {
        const stillRunning = await fetchOnce()
        schedulePoll(stillRunning ? POLL_RUNNING_MS : POLL_SETTLE_MS, stillRunning ? remaining : remaining - 1)
      }, delay)
    },
    [fetchOnce],
  )

  useEffect(() => {
    cancelledRef.current = false
    let wasDismissed = false
    try {
      wasDismissed = sessionStorage.getItem(DISMISS_KEY) === '1'
    } catch {
      wasDismissed = false
    }
    setDismissed(wasDismissed)

    // 即使横幅被关闭也要探测一次：进行中的更新必须能显示出来
    fetchOnce().then((running) => {
      if (running) schedulePoll(POLL_RUNNING_MS, 400)
    })

    return () => {
      cancelledRef.current = true
      clearTimer()
    }
  }, [fetchOnce, schedulePoll])

  // 更新成功后整页刷新一次（只刷一次，避免循环）；仅当运行版本尚未跟上时才刷，
  // 状态文件里的历史 success 残留不会再触发刷新
  const successNeedsReload = info ? shouldReloadAfterUpdate(info.progress, info.current) : false
  useEffect(() => {
    if (!successNeedsReload || reloadedOnce) return
    const t = setTimeout(() => {
      setReloadedOnce(true)
      window.location.reload()
    }, 1500)
    return () => clearTimeout(t)
  }, [successNeedsReload, reloadedOnce])

  async function triggerUpdate(force: boolean) {
    setStarting(true)
    setErrorText('')
    try {
      const res = await fetch('/api/update', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ force }),
      })
      if (res.ok) {
        try {
          sessionStorage.removeItem(DISMISS_KEY)
        } catch {
          // sessionStorage 不可用时忽略
        }
        setDismissed(false)
        setInfo((prev) =>
          prev
            ? { ...prev, progress: { ...prev.progress, running: true, state: 'running', stage: 'init' } }
            : prev,
        )
        schedulePoll(POLL_RUNNING_MS, 400)
      } else {
        const body = await res.json().catch(() => ({}))
        setErrorText(typeof body?.error === 'string' ? body.error : '启动更新失败')
        // 409 = 已有进程在跑，转入轮询观察
        if (res.status === 409) schedulePoll(POLL_RUNNING_MS, 400)
      }
    } catch {
      setErrorText('网络错误，请重试')
    } finally {
      setStarting(false)
    }
  }

  if (!info) return null

  const { progress } = info
  if (
    !shouldShowBanner({
      updateAvailable: info.updateAvailable,
      progress,
      dismissed,
      current: info.current,
    })
  ) {
    return null
  }

  const isFailure = progress.state === 'failed'
  const isRunning = progress.running
  const isSuccess = progress.state === 'success'
  const accent = isFailure ? '#cf222e' : isSuccess ? '#22863a' : '#b08800'
  const canTrigger = canTriggerUpdate({ updateAvailable: info.updateAvailable, progress })

  return (
    <div
      role="alert"
      style={{
        display: 'flex',
        alignItems: 'center',
        gap: 8,
        padding: '6px 12px',
        fontSize: 13,
        background: `color-mix(in srgb, ${accent} 12%, transparent)`,
        color: accent,
        borderBottom: `1px solid color-mix(in srgb, ${accent} 30%, transparent)`,
      }}
    >
      {isRunning ? (
        <Loader2 size={14} className="spin" style={{ flex: 'none' }} />
      ) : isFailure ? (
        <RefreshCw size={14} style={{ flex: 'none' }} />
      ) : (
        <ArrowUpCircle size={14} style={{ flex: 'none' }} />
      )}

      <span style={{ flex: 1 }}>
        {bannerText(info)}
        {errorText && <span style={{ opacity: 0.85 }}> · {errorText}</span>}
      </span>

      {canTrigger && (
        <button
          type="button"
          className="btn btn-primary"
          disabled={starting}
          onClick={() => triggerUpdate(isFailure && !info.updateAvailable)}
          style={{ height: 24, padding: '0 10px', fontSize: 12 }}
        >
          {starting ? '启动中…' : isFailure ? '重试' : '更新'}
        </button>
      )}

      {info.htmlUrl && !isRunning && (
        <a
          href={info.htmlUrl}
          target="_blank"
          rel="noreferrer"
          style={{ color: 'inherit', textDecoration: 'underline', flex: 'none' }}
        >
          发布页
        </a>
      )}

      {!isRunning && (
        <button
          type="button"
          aria-label="关闭更新提示"
          onClick={() => {
            try {
              sessionStorage.setItem(DISMISS_KEY, '1')
            } catch {
              // sessionStorage 不可用时仅本次组件内隐藏
            }
            setDismissed(true)
          }}
          style={{
            background: 'none',
            border: 'none',
            color: 'inherit',
            cursor: 'pointer',
            flex: 'none',
            padding: '2px 4px',
            display: 'flex',
          }}
        >
          <X size={14} />
        </button>
      )}
    </div>
  )
}