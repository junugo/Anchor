// 更新横幅的显隐判定与文案（纯函数，供 UpdateBanner 组件与单测共用）

export interface BannerProgress {
  running: boolean
  state: 'idle' | 'running' | 'success' | 'failed'
  stage: string
  message: string
  toTag: string | null
}

/**
 * 横幅是否显示。除了「有新版本」，更新进行中或刚失败也要显示——
 * 否则用户点完更新、web 进程重启后页面刷新，横幅消失，看不到结果。
 * 成功态只在「已更新到的版本 ≠ 当前运行版本」时显示（即重启前的窗口期），
 * 进程重启后版本已一致，横幅自然消失，不会长期占位。
 */
export function shouldShowBanner(opts: {
  updateAvailable: boolean
  progress: BannerProgress
  dismissed: boolean
  current: string
}): boolean {
  const { progress } = opts
  if (progress.running || progress.state === 'failed') return true
  if (progress.state === 'success') {
    return !!progress.toTag && progress.toTag !== `v${opts.current}` && progress.toTag !== opts.current
  }
  return opts.updateAvailable && !opts.dismissed
}

/** 阶段名 → 中文文案（未知阶段回退为「更新中」） */
const STAGE_LABELS: Record<string, string> = {
  init: '准备中',
  resolve: '检查最新版本',
  check: '检查当前版本',
  bootstrap: '初始化仓库',
  fetch: '拉取版本',
  checkout: '切换版本',
  install: '安装依赖',
  build: '构建中',
  restart: '重启服务',
  done: '完成',
  idle: '已是最新',
  failed: '失败',
}

export function stageLabel(stage: string): string {
  return STAGE_LABELS[stage] ?? '更新中'
}

/** 横幅主体文案 */
export function bannerText(opts: {
  current: string
  latest: string | null
  updateAvailable: boolean
  progress: BannerProgress
}): string {
  const { progress } = opts
  if (progress.running) {
    return `正在${stageLabel(progress.stage)}…（服务会短暂重启）`
  }
  if (progress.state === 'failed') {
    return progress.message || '更新失败，请查看服务器日志 .anchor-update.log'
  }
  if (progress.state === 'success') {
    return `已更新到 ${progress.toTag ?? opts.current}`
  }
  if (opts.latest) {
    return `发现新版本 ${opts.latest}（当前 ${opts.current}）`
  }
  return `当前 ${opts.current}`
}

/**
 * 更新成功后是否需要整页刷新。仅当「已更新到的版本 ≠ 当前运行版本」时才刷——
 * 即更新完成但 web 进程尚未重启的窗口期。状态文件里的 success 是终态残留
 * （重启后版本已一致），不刷新，避免每次打开页面都被无限循环刷新。
 */
export function shouldReloadAfterUpdate(progress: BannerProgress, current: string): boolean {
  if (progress.state !== 'success') return false
  return !!progress.toTag && progress.toTag !== `v${current}` && progress.toTag !== current
}

/** 是否显示「更新」按钮：有新版，或上次失败允许重试；正在跑时不显示 */
export function canTriggerUpdate(opts: {
  updateAvailable: boolean
  progress: BannerProgress
}): boolean {
  if (opts.progress.running) return false
  return opts.updateAvailable || opts.progress.state === 'failed'
}