// 更新脚本启动器：以脱离进程组的方式后台运行 scripts/update.sh。
//
// 关键约束：脚本最后一步是 `pm2 restart anchor`，会杀掉当前 web 进程。
// 因此必须 detached + unref，让脚本独立于本进程的进程组存活（POSIX 下
// spawn detached 等价 setsid），否则重启会连脚本一起带走，构建永远不完成。
import { spawn } from 'node:child_process'
import path from 'node:path'
import { getRepoRoot, resolveUpdateScript } from './status'

export type UpdateLaunchResult =
  | { ok: true; pid: number }
  | { ok: false; error: string }

/** 测试钩子：注入替身，避免单测真的 spawn 子进程跑构建 */
let launchImpl: ((opts: { force?: boolean; repoRoot?: string }) => UpdateLaunchResult) | null = null

/** 测试用：替换启动实现；传 null 恢复真实实现 */
export function injectLaunchForTest(fn: typeof launchImpl): void {
  launchImpl = fn
}

/**
 * 启动更新脚本。成功即返回 pid，调用方不必等待脚本结束。
 * force=true 时即使已是最新 tag 也重建（横幅「重试」用）。
 */
export function launchUpdateScript(
  opts: { force?: boolean; repoRoot?: string } = {},
): UpdateLaunchResult {
  if (launchImpl) return launchImpl(opts)
  const repoRoot = opts.repoRoot ?? getRepoRoot()
  const script = resolveUpdateScript(repoRoot)
  if (!script) {
    return {
      ok: false,
      error: '未找到 scripts/update.sh —— 该部署方式不支持页内更新，请在服务器上手动拉取新版本',
    }
  }

  const args = [script]
  if (opts.force) args.push('--force')

  try {
    const child = spawn('bash', args, {
      cwd: repoRoot,
      // 脚本自己会把输出 tee 到 .anchor-update.log
      stdio: 'ignore',
      detached: true,
      env: {
        ...process.env,
        // 保证子进程 PATH 里能拿到 node / pm2（pm2 由 systemd/宝塔管理时常见缺项）
        PATH: [path.dirname(process.execPath), process.env.PATH].filter(Boolean).join(path.delimiter),
      },
    })
    child.unref()
    if (!child.pid) return { ok: false, error: '更新进程启动失败（无 pid）' }
    return { ok: true, pid: child.pid }
  } catch (err) {
    return { ok: false, error: `更新进程启动失败：${(err as Error).message}` }
  }
}