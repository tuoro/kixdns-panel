import { configDefaults, defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  plugins: [vue()],
  server: {
    host: '127.0.0.1',
    port: 4173,
    proxy: {
      '/api': 'http://127.0.0.1:5738',
    },
  },
  build: {
    target: 'es2022',
    sourcemap: false,
    // 字体永远输出成文件，不内联成 data:：服务端 CSP 是 default-src 'self'，data: 字体会被挡掉。
    // Fonts are always emitted as files, never inlined as data: — the server's CSP
    // (default-src 'self') blocks data: fonts.
    assetsInlineLimit: (filePath) => (/\.(woff2?|ttf|otf)$/i.test(filePath) ? false : undefined),
  },
  test: {
    environment: 'node',
    // 写了 exclude 就会顶掉默认值，所以把默认的 node_modules、.git 接回来；不然依赖包里自带的 *.spec.ts
    // （比如 Playwright 1.66 的示例模板）会被当成单元测试跑
    // Setting exclude replaces the defaults, so node_modules and .git are added back; otherwise a *.spec.ts shipped
    // inside a dependency (such as Playwright 1.66's example templates) runs as a unit test
    exclude: [...configDefaults.exclude, 'e2e/**'],
  },
})
