// 更新状态读取：解析 scripts/update.sh 写入的 .anchor-update-status.json。
// 供 /api/update 与 dashboard 横幅使用。纯函数部分（parse/evaluate）可单测，
// 文件 IO 与进程存活判定集中在 readUpdateStatus / isProcessAlive。
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/** update.sh 写入的状态文件结构（字段含义见脚本 status() ） */
export interface UpdateStatus {
  state: 'running' | 'success' | 'failed'
  stage: string
  fromTag: string | null
  toTag: string | null
  /** Unix 秒 */
  startedAt: number | null
  /** Unix 秒 */
  updatedAt: number
  /** Unix 秒；终态才有值 */
  finishedAt: number | null
  message: string
  pid: number | null
  log: string
}

/** 对外暴露的进度视图：把「脚本进程是否还活着」折算进 running */
export interface UpdateProgress {
  running: boolean
  state: 'idle' | 'running' | 'success' | 'failed'
  stage: string
  message: string
  fromTag: string | null
  toTag: string | null
  startedAt: number | null
  finishedAt: number | null
}

/** 进程消失后仍显示 running 的容忍窗口：超过即判定为异常中断 */
export const STALE_RUNNING_MS = 30 * 60 * 1000

const STATUS_FILENAME = '.anchor-update-status.json'
const SCRIPT_RELATIVE = path.join('scripts', 'update.sh')

/**
 * 仓库根目录：apps/web/lib/update/status.ts 上溯四级。
 * 用 import.meta.url 而非 process.cwd()，避免 pm2 / tsx 工作目录差异。
 * ANCHOR_UPDATE_REPO_ROOT 可显式覆盖（web 与源码分离部署、测试隔离场景）。
 */
export function getRepoRoot(): string {
  const override = process.env.ANCHOR_UPDATE_REPO_ROOT
  if (override) return path.resolve(override)
  return path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..')
}

export function getStatusFilePath(repoRoot: string = getRepoRoot()): string {
  return path.join(repoRoot, STATUS_FILENAME)
}

/** 更新脚本路径；不存在时返回 null（打包部署场景没有 scripts/ 时用于给出明确报错） */
export function resolveUpdateScript(repoRoot: string = getRepoRoot()): string | null {
  const script = path.join(repoRoot, SCRIPT_RELATIVE)
  return fs.existsSync(script) ? script : null
}

/** 解析状态文件文本；结构不合法一律视为无状态（静默降级，不影响主流程） */
export function parseUpdateStatus(raw: string | null): UpdateStatus | null {
  if (!raw) return null
  let data: unknown
  try {
    data = JSON.parse(raw)
  } catch {
    return null
  }
  if (!data || typeof data !== 'object') return null
  const o = data as Record<string, unknown>
  const state = o['state']
  if (state !== 'running' && state !== 'success' && state !== 'failed') return null
  const num = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null)
  const str = (v: unknown): string | null => (typeof v === 'string' && v ? v : null)
  return {
    state,
    stage: typeof o['stage'] === 'string' ? o['stage'] : '',
    fromTag: str(o['fromTag']),
    toTag: str(o['toTag']),
    startedAt: num(o['startedAt']),
    updatedAt: num(o['updatedAt']) ?? 0,
    finishedAt: num(o['finishedAt']),
    message: typeof o['message'] === 'string' ? o['message'] : '',
    pid: num(o['pid']),
    log: typeof o['log'] === 'string' ? o['log'] : '',
  }
}

/**
 * 把状态折算成进度视图。
 * running 的判定要同时满足：状态是 running、未超过容忍窗口、且脚本进程仍存活。
 * 进程已消失（构建中途被 kill / 机器重启）→ 显式降级为 failed，避免横幅永久转圈。
 */
export function evaluateUpdateProgress(
  status: UpdateStatus | null,
  opts: { nowMs: number; isAlive: boolean },
): UpdateProgress {
  if (!status) {
    return {
      running: false,
      state: 'idle',
      stage: '',
      message: '',
      fromTag: null,
      toTag: null,
      startedAt: null,
      finishedAt: null,
    }
  }
  const base = {
    stage: status.stage,
    fromTag: status.fromTag,
    toTag: status.toTag,
    startedAt: status.startedAt,
    finishedAt: status.finishedAt,
  }
  if (status.state !== 'running') {
    return { running: false, state: status.state, message: status.message, ...base }
  }
  const updatedAtMs = status.updatedAt * 1000
  const stale = opts.nowMs - updatedAtMs > STALE_RUNNING_MS
  if (!opts.isAlive || stale) {
    return {
      running: false,
      state: 'failed',
      message: '更新进程已退出，请查看服务器日志 .anchor-update.log',
      ...base,
    }
  }
  return { running: true, state: 'running', message: status.message, ...base }
}

/** 进程存活探测：ESRCH 表示不存在；权限不足（EPERM）按存活处理，避免误判 */
export function isProcessAlive(pid: number | null): boolean {
  if (!pid || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (err) {
    return (err as NodeJS.ErrnoException).code === 'EPERM'
  }
}

/** 读取当前进度；状态文件缺失/损坏时返回 idle */
export function readUpdateProgress(repoRoot: string = getRepoRoot(), nowMs: number = Date.now()): UpdateProgress {
  let raw: string | null = null
  try {
    raw = fs.readFileSync(getStatusFilePath(repoRoot), 'utf8')
  } catch {
    raw = null
  }
  const status = parseUpdateStatus(raw)
  return evaluateUpdateProgress(status, { nowMs, isAlive: isProcessAlive(status?.pid ?? null) })
}