'use client'

import React, { useCallback, useEffect, useState } from 'react'
import { ReviewTrendChart } from '@/components/ReviewTrendChart'
import { PeakHoursGrid } from '@/components/PeakHoursGrid'
import type { ReviewData } from '@anchor/db'

function formatHour(h: number | null): string {
  if (h == null) return '—'
  return `${String(h).padStart(2, '0')}:00–${String((h + 1) % 24).padStart(2, '0')}:00`
}

function fmtUnix(unix: number): string {
  return new Date(unix * 1000).toLocaleString('zh-CN', {
    month: 'numeric',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}

export default function ReviewPage() {
  const [data, setData] = useState<ReviewData | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      // 浏览器同源请求自动携带 anchor_session Cookie，由 (main)/layout 的 AuthGate 守卫登录态
      const res = await fetch('/api/review', { cache: 'no-store' })
      if (!res.ok) throw new Error(`HTTP ${res.status}`)
      setData((await res.json()) as ReviewData)
    } catch (err) {
      setError(err instanceof Error ? err.message : '网络错误')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    load()
  }, [load])

  return (
    <main className="review-page">
      <header className="review-header">
        <h1>本周复盘</h1>
        {data && (
          <span className="review-range">
            {data.weekRange.start} – {data.weekRange.end}
          </span>
        )}
      </header>

      {loading && <p style={{ color: 'var(--text-secondary)' }}>加载中…</p>}

      {!loading && error && (
        <section className="review-section">
          <p style={{ color: 'var(--color-curfew)' }}>加载失败：{error}</p>
          <button type="button" className="btn btn-secondary" style={{ marginTop: '8px' }} onClick={load}>
            重试
          </button>
        </section>
      )}

      {!loading && !error && data && (
        <>
          <section className="review-section">
            <h2>AI 洞察</h2>
            <p className="insight-text">{data.weeklyInsight?.text ?? '暂无本周洞察，将在下次分析时自动生成。'}</p>
          </section>

          <section className="review-section">
            <h2>记忆模式</h2>
            <div className="memory-grid">
              {[
                { label: '睡眠模式', value: data.userMemory?.sleepPattern },
                { label: '解离模式', value: data.userMemory?.dissociationPattern },
                { label: '情绪走势', value: data.userMemory?.moodTrend },
                { label: '干预反应', value: data.userMemory?.responseToIntervention },
              ].map(item => item.value ? (
                <div key={item.label} className="memory-card">
                  <div className="memory-label">{item.label}</div>
                  <div className="memory-value">{item.value}</div>
                </div>
              ) : null)}
            </div>
          </section>

          <section className="review-section">
            <h2>节律趋势</h2>
            {data.trends.length === 0 ? (
              <p className="empty">本周暂无节律数据</p>
            ) : (
              <ReviewTrendChart data={data.trends} />
            )}
          </section>

          <section className="review-section">
            <h2>峰值时段</h2>
            <div className="peak-list">
              <div className="peak-item">
                <span className="peak-dot work" />
                <span>深度工作峰值：{formatHour(data.peakHours.workPeak)}</span>
              </div>
              <div className="peak-item">
                <span className="peak-dot distraction" />
                <span>分心峰值：{formatHour(data.peakHours.distractionPeak)}</span>
              </div>
            </div>
            <PeakHoursGrid workPeak={data.peakHours.workPeak} distractionPeak={data.peakHours.distractionPeak} />
          </section>

          <section className="review-section">
            <h2>解离日记回顾</h2>
            {data.dissociationHistory.length === 0 ? (
              <p className="empty">本周没有已确认的解离记录</p>
            ) : (
              <ul className="diary-list">
                {data.dissociationHistory.map((item) => (
                  <li key={item.id} className="diary-item">
                    <time>{fmtUnix(item.startTime)}</time>
                    <span>{Math.round(item.durationMs / 1000 / 60)} 分钟 · {item.userChoice}</span>
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="review-section">
            <h2>AI 对话摘要</h2>
            {data.conversationSummaries.length === 0 ? (
              <p className="empty">暂无对话摘要</p>
            ) : (
              <ul className="summary-list">
                {data.conversationSummaries.map((item) => (
                  <li key={item.id} className="summary-item">
                    <time>{item.dateRangeStart}</time>
                    <p>{item.summary}</p>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </>
      )}
    </main>
  )
}
