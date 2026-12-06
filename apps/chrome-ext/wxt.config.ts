import { defineConfig } from 'wxt'

export default defineConfig({
  manifest: {
    name: 'Anchor',
    // 版本号唯一真相源是 package.json（wxt 会 fallback 取它）。
    // 不要在此处再写 version，否则会覆盖 package.json 造成双源漂移：
    // manifest 里的旧版本会让 options 页的更新提示永远「发现新版本」。
    description: 'Anchor 网页行为感知与宵禁拦截',
    permissions: ['tabs', 'activeTab', 'storage', 'alarms', 'favicon'],
    host_permissions: ['<all_urls>'],
    icons: {
      16: 'icon/16.png',
      32: 'icon/32.png',
      48: 'icon/48.png',
      128: 'icon/128.png',
    },
  },
})
