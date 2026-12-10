<script setup lang="ts">
import { ChartColumn, CircleAlert, CircleX, Clock, Eraser, ListChecks, Power, RefreshCw, SlidersHorizontal } from '@lucide/vue'
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { CONFIG_WRITTEN_EVENT, apiRequest } from '../api/client'
import type { CacheFlushResult, ConfigDocument, ConfigVersion, ConfigVersions, Overview, QueryStatsSnapshot, RuleCount, ServiceStatus, StatsClearResult } from '../api/types'
import { readConfig } from '../config-model/document'
import type { Model } from '../config-model/model'
import { traceNames, type TraceNames } from '../config-model/trace-names'
import { destinationOfRow } from '../querylog'
import { requestDestinations, type KernelPipeline } from '../request-destinations'
import { runningVersionId } from '../running-version'
import UiDotText from '../components/ui/UiDotText.vue'
import UiEmpty from '../components/ui/UiEmpty.vue'
import UiNumber from '../components/ui/UiNumber.vue'
import UiPageHeader from '../components/ui/UiPageHeader.vue'
import UiTabs from '../components/ui/UiTabs.vue'
import { useConfirm } from '../composables/useConfirm'
import { useConnection } from '../composables/useConnection'
import { backUnconfirmed, downShownHere, noteRead, readBeforeTelling, useServiceStart } from '../composables/useServiceStart'
import { serviceLabel as labelOfService, serviceTone as toneOfService, type ServiceTone } from '../service-state'
import { settingNames } from '../config-editor/schema'
import KernelNotes from '../components/KernelNotes.vue'
import { dataNote, describeProblem, noticesOf, problemsNote, type KernelNote } from '../kernel-problems'
import { useToast } from '../composables/useToast'
import { HEALTH_LABELS, cacheComposition, flowView, rcodeDistribution, latencyBasis, recentWindowLabel, settledAttempts, upstreamBasis, upstreamHealth } from '../dashboard-presentation'
import type { ShareRow, UpstreamHealth } from '../dashboard-presentation'
import { dashboardRuntimeState, emptyOverview, emptyQueryStats, hasStaleDashboardData, supportsQueryStats, supportsUpstreamPrecision } from '../dashboard-state'
import { lastBucketUnfinished, sparkline, trendEnd, trendIsLive } from '../trend'
import { vSwap } from '../ui/motion'
import { softBreakParts } from '../ui/soft-breaks'
import { errorMessage, formatDuration, formatNumber, formatPercent, shortHash, upstreamSuccessRate } from '../utils'
import GlueText from '../config-v2/GlueText.vue'

const overview = ref<Overview | null>(null)
// 概览是登录后先看到的一页：KixDNS 眼下的 Geo 数据问题，和内核不认面板配置块（那样什么都存不上）先在这里说；只认活着的 KixDNS 报的
// The overview is the first page after signing in: what KixDNS finds wrong with the Geo data right now, and a kernel not taking the panel's
// block (nothing can be saved then), are said here first; only a live KixDNS's report counts
const kernelNotes = computed(() => {
  const active = overview.value?.live ? overview.value.active_config : null
  if (!active) return []
  const problems = problemsNote(noticesOf(active.problems, active.coded_problems), null)
  return [problems?.update ? problems : null, dataNote(noticesOf(active.data_warnings, active.coded_data_warnings))].filter((note): note is KernelNote => note !== null)
})
// 上次应用为什么失败：内核带着代号逐条列了原因（声明 message_codes_v1 的内核）就按代号说成中文，一条接一条；没有时照它那一句原话
// Why the last apply failed: with the reasons listed one by one and coded (kernels declaring message_codes_v1) they are said in Chinese by
// their codes, one after another; otherwise its one sentence of words stands
const reloadWords = computed(() => {
  const reload = overview.value?.active_config.last_reload
  return reload && !reload.success && reload.coded_problems?.length ? reload.coded_problems.map((notice) => describeProblem(notice, null)).join('；') : null
})
const service = ref<ServiceStatus | null>(null)
const stats = ref<QueryStatsSnapshot | null>(null)
const loading = ref(true)
const refreshing = ref(false)
const requesting = ref(false)
const flushing = ref(false)
const statsLoading = ref(false)
const statsClearing = ref(false)
const statsWindow = ref(86_400)
const overviewError = ref('')
const serviceError = ref('')
const statsError = ref('')
// 最近一次读到运行数据的时刻：页头的「更新于」和没有采集时刻的快照都用它
// When runtime data was last read: the header's 更新于, and snapshots that carry no capture time
const loadedAt = ref<number | null>(null)
const toast = useToast()
const confirm = useConfirm()
const activeView = ref('runtime')
const views = [
  { value: 'runtime', label: '运行情况' },
  { value: 'stats', label: '查询排行' },
  { value: 'rules', label: '规则命中' },
]
let timer: number | undefined
let statsTimer: number | undefined
let pendingLoad: Promise<void> | null = null
let pendingStatsLoad: Promise<void> | null = null

const statsWindows = [
  { label: '1 小时', value: 3_600 },
  { label: '6 小时', value: 21_600 },
  { label: '24 小时', value: 86_400 },
]

const runtimeState = computed(() => dashboardRuntimeState(overview.value, service.value))
const statsSupported = computed(() => supportsQueryStats(overview.value?.health.capabilities ?? []))
const runtimeUnavailable = computed(() => hasStaleDashboardData(runtimeState.value))
// 手上是快照（KixDNS 停了、读不到）：数据截在快照那一刻，时段从那里往前说，判定也是那一刻的，页头不说成现在
// What is in hand is a snapshot (KixDNS stopped or unreadable): the data ends at the snapshot, periods count back from there, and the
// verdicts are that moment's, so the header does not present them as current
const snapshotData = computed(() => runtimeState.value !== 'live')
// 连不上面板时按了只会失败：和 KixDNS 没在跑一样停用 / With the panel unreachable a press could only fail: disabled as when KixDNS is not running
const runtimeControlsDisabled = computed(() => runtimeState.value !== 'live' || panelDown.value)
const displayOverview = computed(() => overview.value ?? (runtimeState.value === 'stopped-empty' ? emptyOverview() : null))
const showStatsSection = computed(() => statsSupported.value || runtimeState.value === 'stopped-empty')
const displayStats = computed(() => stats.value ?? (runtimeState.value === 'stopped-empty' ? emptyQueryStats(statsWindow.value) : null))
const maxClient = computed(() => Math.max(1, ...(stats.value?.clients.map((item) => item.count) ?? [])))
const maxDomain = computed(() => Math.max(1, ...(stats.value?.domains.map((item) => item.count) ?? [])))

// ---------- 页头：按服务状态写事实，和系统页同一种写法 ----------
// ---------- Header: facts by service state, written as on the system page ----------
type Tone = ServiceTone
const serviceTone = computed<Tone>(() => toneOfService(service.value))
const serviceLabel = computed(() => labelOfService(service.value))
// 连不上面板时，上次读到的状态已经不能当真：点变灰，写「状态未知」，不再写「已运行」，连上后恢复（顶上的横幅说为什么）；
// 配置版本和「更新于」照写——后者正说明这些数是什么时候读到的
// While the panel is unreachable the last state read can no longer be trusted: the dot turns grey and reads 状态未知 and 已运行 is
// dropped, restored on reconnect (the banner above says why); the config version and 更新于 stay, the latter saying when these figures were read
const { down: panelDown } = useConnection()
const headTone = computed<Tone>(() => (panelDown.value ? 'off' : serviceTone.value))
// 宽屏「状态」标签下面只写「未知」（不说两遍「状态」）；手机没有标签，写「状态未知」 / Under the wide 状态 label it reads 未知 (not 状态 twice); phones have no label and read 状态未知
const headLabel = computed(() => (panelDown.value ? '状态未知' : service.value ? serviceLabel.value : '暂不可用'))
// 「运行中 · active/running」是同一件事说两遍；只有不寻常的状态，systemd 的原始写法才多带了信息（同系统页）。
// "运行中 · active/running" says one thing twice; only unusual states carry information in systemd's own words (as on the system page).
const unusualServiceState = computed(() => {
  // 服务端看出它起不来时不写 systemd 的原话（重试那一下是 active/running，跟着闪） / Not systemd's words when the server sees it
  // not coming up (a retry reads active/running and would flicker)
  if (service.value?.did_not_come_up) return ''
  const current = service.value
  const state = current ? `${current.active_state}/${current.sub_state}` : ''
  return state && !['active/running', 'inactive/dead'].includes(state) ? state : ''
})
function clock(ms: number, seconds: boolean): string {
  const date = new Date(ms)
  const time = date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', ...(seconds ? { second: '2-digit' } : {}), hour12: false })
  if (date.toDateString() === new Date().toDateString()) return time
  return `${String(date.getMonth() + 1).padStart(2, '0')}/${String(date.getDate()).padStart(2, '0')} ${time}`
}
const snapshotLabel = computed(() => {
  const captured = overview.value?.captured_at_unix ? overview.value.captured_at_unix * 1000 : loadedAt.value
  return captured ? clock(captured, false) : ''
})
const updatedLabel = computed(() => (loadedAt.value ? clock(loadedAt.value, true) : ''))
// 页头服务状态后面还跟什么：实时写运行时长和更新时刻，读不到实时数据写快照时刻 / What follows the service state: uptime and update time when live, the snapshot time otherwise
const metaTail = computed<'live' | 'snapshot' | ''>(() => (runtimeState.value === 'live' && overview.value ? 'live' : runtimeUnavailable.value && snapshotLabel.value ? 'snapshot' : ''))

// ---------- 页级提示：一次只出一条，读取错误写进原因行 ----------
// ---------- Page notice: one at a time, a read error goes in its reason line ----------
interface PageNotice { tone: 'warn' | 'err' | 'off'; icon: typeof CircleAlert; title: string; reason: string; action?: 'retry' | 'config' | 'fix' | 'logs' | 'start'; phoneOnly?: boolean }
// 原因行把几条读取错误和一句「接下来会怎样」连成一段 / The reason line joins the read errors and one sentence on what happens next
function reasonOf(...parts: string[]): string {
  return parts.filter(Boolean).map((part) => part.replace(/[。；;.]$/, '')).join('；') + '。'
}
const notice = computed<PageNotice | null>(() => {
  // 连不上面板时顶上的横幅已经说了为什么、也有重试：这里只说手上的数是什么时候读到的，不再复述原因、不给第二个重试，也不给按了只会失败的「启动」
  // With the panel unreachable the banner above says why and offers the retry: this only says when the figures in hand were read, without restating the cause,
  // a second retry, or a 启动 that could only fail
  // 宽屏页头的「更新于」已经写了读到的时刻，这一行只给手机（手机页头没有这一项） / On wide screens the header's 更新于 already gives the read time, so this line is for phones only (their header lacks it)
  if (panelDown.value) return loadedAt.value ? { tone: 'off', icon: Clock, title: `显示 ${updatedLabel.value} 读到的数据`, reason: '', phoneOnly: true } : { tone: 'off', icon: Clock, title: '连上面板后自动打开', reason: '' }
  if (loading.value) return null
  const snapshot = snapshotLabel.value ? ` ${snapshotLabel.value} ` : ''
  // 运行数据的错误不带前缀（标题已经说了是运行数据）；服务状态的错误带「服务状态：」，和它分得开
  // A runtime-data error goes unprefixed (the title already says so); a service error carries 服务状态： to tell the two apart
  const serviceErrorPart = serviceError.value ? `服务状态：${serviceError.value}` : ''
  // 服务不是干净地停着（启动失败、正在启动、正在停止），提示和页头说同一件事
  // When the service is not cleanly stopped (failed, starting, stopping), the notice says what the header says
  const tone = serviceTone.value
  const serviceTitle = tone === 'err' ? 'KixDNS 启动失败' : tone === 'warn' ? `KixDNS ${serviceLabel.value}` : ''
  // 原因按状态说接下来会怎样：启动失败指去日志；正在启动说完成后自动更新；正在停止不许诺什么
  // The reason says what comes next by state: a failure points to the logs, a start updates on completion, a stop promises nothing
  // 起不来、又有可以退回的设置：指到配置页（那里的提示条能退回），不指日志 / Not coming up with changed settings that can go back:
  // point to the config page (its notice can put them back) rather than the logs
  // 不能退回、有还没写进配置文件的待应用版本时同样指到配置页（那里能写进去） / With nothing to put back and a pending version not
  // yet in the file, it points to the config page too (where it can be written in)
  const rollback = service.value?.restart_rollback
  const writable = service.value?.pending_writable
  const serviceNotice = (shown: string): PageNotice => tone === 'err' && rollback
    ? { tone: 'err', icon: CircleX, title: serviceTitle, reason: reasonOf(shown, `可能是改过的设置让 KixDNS\u00a0起不来，可以退回：${settingNames(Object.keys(rollback))}`), action: 'fix' }
    : tone === 'err' && writable
    ? { tone: 'err', icon: CircleX, title: serviceTitle, reason: reasonOf(shown, `版本\u00a0#${writable}\u00a0还没写进配置文件，可以到配置页写进去`), action: 'fix' }
    : tone === 'err'
    ? { tone: 'err', icon: CircleX, title: serviceTitle, reason: reasonOf(shown, '起不来的原因在运行日志里'), action: 'logs' }
    : { tone: 'warn', icon: CircleAlert, title: serviceTitle, reason: reasonOf(shown, service.value?.active_state === 'activating' ? '启动完成后概览会自动更新' : '') }
  switch (runtimeState.value) {
    case 'stopped-empty':
      return serviceTitle
        ? serviceNotice('还没有运行数据')
        : { tone: 'off', icon: Power, title: 'KixDNS 已停止', reason: reasonOf('还没有运行数据', '「启动\u00a0KixDNS」\u2060后概览会自动更新'), action: 'start' }
    case 'stopped-snapshot':
      // 起不来不是停了：不说「停止前」 / Not coming up is not a stop: no 停止前
      return serviceTitle
        ? serviceNotice(tone === 'err' ? `显示${snapshot}的快照` : `显示停止前${snapshot}的快照`)
        : { tone: 'off', icon: Power, title: 'KixDNS 已停止', reason: reasonOf(`显示停止前${snapshot}的快照`, '「启动\u00a0KixDNS」\u2060后概览会自动更新'), action: 'start' }
    case 'unavailable-snapshot':
      // systemd 重试的那一下服务是 active：服务端看出它起不来时照「启动失败」说 / During a systemd retry the service reads active:
      // when the server sees it not coming up, it is told as 启动失败
      if (tone === 'err') return serviceNotice(`显示${snapshot}的快照`)
      return { tone: 'warn', icon: CircleAlert, title: '实时数据暂不可用', reason: reasonOf(overviewError.value || 'KixDNS 暂时没有回应', serviceErrorPart, `显示${snapshot}的快照，恢复后会自动更新`), action: 'retry' }
    case 'unavailable':
      return { tone: 'err', icon: CircleX, title: '读不到运行数据', reason: reasonOf(overviewError.value, serviceErrorPart, '页面每 15 秒自动重试'), action: 'retry' }
    default: {
      // 手上的数据还标着实时，但最近一次刷新失败了：和上面同一件事，写法一样
      // The data in hand is still marked live but the latest refresh failed: the same situation as above, written the same way
      if (overviewError.value) return { tone: 'warn', icon: CircleAlert, title: '实时数据暂不可用', reason: reasonOf(overviewError.value, serviceErrorPart, `显示 ${updatedLabel.value} 读到的数据，恢复后会自动更新`), action: 'retry' }
      const reload = overview.value?.active_config.last_reload
      if (overview.value && reload && !reload.success) {
        // 卡片里有失败原文时才指过去 / Point to the card only when it actually shows the failure text
        return { tone: 'warn', icon: CircleAlert, title: '配置应用失败', reason: reasonOf(runningVersion.value !== null ? `新配置没有生效，仍按配置版本 #${runningVersion.value} 运行` : '新配置没有生效，仍按之前的配置运行', reload.error ? '失败原因见下方「当前运行配置」' : ''), action: 'config' }
      }
      return serviceError.value ? { tone: 'warn', icon: CircleAlert, title: '服务状态读取失败', reason: reasonOf(serviceError.value), action: 'retry' } : null
    }
  }
})


// ---------- 查询量卡：启动以来的累计，三项小计里成功率、缓存命中和它同一段账，延迟单独写时段 ----------
// ---------- Volume card: the lifetime total; of the three sub-figures, success and cache hits share its clock, latency names its own ----------
const finishedTotal = computed(() => {
  const finished = displayOverview.value?.metrics.requests_finished
  return finished ? finished.completed + finished.failed + finished.cancelled : 0
})
const finishedShare = (value: number) => (finishedTotal.value ? value / finishedTotal.value : 0)

const precisionSupported = computed(() => supportsUpstreamPrecision(displayOverview.value?.health.capabilities ?? []))
const recentWindow = computed(() => displayOverview.value?.metrics.recent_window_seconds ?? null)
function latencyParts(value: number): { figure: string; unit: string } {
  // 1 秒以上写秒：「2480 ms」要读者自己换算，「2.5 s」一眼就是慢
  // A second or more is written in seconds: 2480 ms makes the reader convert, 2.5 s reads as slow at once
  // 先取整再定单位：999.6 ms 取整是 1000，要写成 1.0 s，不写「1000 ms」
  // Round before choosing the unit: 999.6 ms rounds to 1000, which is written 1.0 s, never 1000 ms
  const tenths = Math.round(value * 10) / 10
  if (tenths < 10) return { figure: tenths.toFixed(1), unit: 'ms' }
  const rounded = Math.round(value)
  if (rounded >= 1000) return { figure: (value / 1000).toFixed(1), unit: 's' }
  return { figure: String(rounded), unit: 'ms' }
}
function formatLatency(value: number | null): string {
  if (value === null) return '—'
  const parts = latencyParts(value)
  return `${parts.figure} ${parts.unit}`
}
// 平均延迟和上游状态一样看最近一小时；这一小时请求不够时退回启动以来的累计，名称照实写。
// Average latency covers the last hour like upstream status; with too few requests it falls back to the lifetime total, and the name says so.
const speed = computed(() => {
  const metrics = displayOverview.value?.metrics
  if (!metrics) return null
  const basis = latencyBasis(metrics)
  if (basis.latency.samples === 0) return null
  return { period: basis.recent ? recentWindowLabel(recentWindow.value, snapshotData.value) : '启动以来', average: latencyParts(basis.latency.avg_ms) }
})
const cacheLookups = computed(() => displayOverview.value?.metrics.cache_lookups_total ?? 0)
const cacheHitRate = computed(() => {
  const metrics = displayOverview.value?.metrics
  return metrics && cacheLookups.value ? (metrics.cache_hits_fresh + metrics.cache_hits_stale) / cacheLookups.value : 0
})

// ---------- 上游状态 ----------
// 每行的成功率、耗时、次数和明细都取同一个依据：最近一小时，响应不够时是启动以来的累计。
// 排序始终按累计响应次数，免得列表随窗口来回跳。
// Every figure in a row comes from one basis: the last hour, or the lifetime total when there were too few responses.
// Rows always sort by lifetime responses, so the list does not reshuffle as the window moves.
const upstreamRows = computed(() => [...(displayOverview.value?.metrics.upstreams ?? [])]
  .sort((left, right) => settledAttempts(right) - settledAttempts(left))
  .map((item) => {
    const basis = upstreamBasis(item)
    return { ...item, shown: basis.tally, sinceStart: !basis.recent && recentWindow.value !== null, settled: settledAttempts(basis.tally), health: precisionSupported.value ? upstreamHealth(item) : 'pending' as UpstreamHealth }
  }))
const healthCounts = computed(() => {
  const counts = { pending: 0, healthy: 0, degraded: 0, unhealthy: 0 }
  for (const item of upstreamRows.value) counts[item.health] += 1
  return counts
})
// 每一行都退回了累计时，整张卡的时段改写成启动以来；只有部分退回时不逐行标注
// When every row fell back to the lifetime total the card names the whole run as its period; when only some did, the rows are not marked
const allSinceStart = computed(() => upstreamRows.value.length > 0 && upstreamRows.value.every((item) => item.sinceStart))
const ledgerPeriod = computed(() => (allSinceStart.value ? '启动以来' : recentWindowLabel(recentWindow.value, snapshotData.value)))
// 上游状态里有没有耗时：旧增强版整列都没有，右边就写成功率 / Whether there is latency at all: old enhanced builds have none, so the right end shows the success rate
const hasLatency = computed(() => upstreamRows.value.some((item) => item.shown.avg_latency_ms !== null))
// 页头的上游事实：个数，后面跟一句判定汇总——全部正常，或各有几个降级、异常、观察中
// The header's upstream fact: the count, then one summary of the verdicts: all healthy, or how many are degraded, unhealthy, still observed
const upstreamFact = computed<string[]>(() => {
  const total = upstreamRows.value.length
  if (!total) return []
  const parts = [`${total} 个`]
  // 连不上面板时判定是上次读到的：只写个数，不在「状态未知」旁边写「全部正常」 / With the panel unreachable the verdicts are last-read: only the count, no 全部正常 beside 状态未知
  // 快照里的判定是快照那一刻的：同样只写个数，不在「已停止」旁边写「全部正常」 / A snapshot's verdicts are that moment's: likewise only the count, no 全部正常 beside 已停止
  if (!precisionSupported.value || panelDown.value || snapshotData.value) return parts
  const { degraded, unhealthy, pending } = healthCounts.value
  if (degraded) parts.push(`${degraded} 个降级`)
  if (unhealthy) parts.push(`${unhealthy} 个异常`)
  if (pending) parts.push(`${pending} 个观察中`)
  if (parts.length === 1) parts.push('全部正常')
  return parts
})
const upstreamKey = (item: { upstream: string; transport: string }) => `${item.upstream}:${item.transport}`
function healthLabel(health: UpstreamHealth): string {
  return precisionSupported.value ? HEALTH_LABELS[health] : '不支持判定'
}
function fallbackShare(item: { transport: string; settled: number; shown: { tcp_fallbacks: number } }): string {
  return item.transport === 'udp' && item.settled > 0 ? formatPercent(item.shown.tcp_fallbacks / item.settled) : '—'
}
// 错误、拒绝、限速、TCP 兜底是排查时才看的数，收进这一行的悬停提示里；限速只有 DoH 会有，TCP 兜底只有 UDP 会有
// Errors, refusals, rate limits and TCP fallback are troubleshooting figures and live in the row's hover title; only DoH is rate limited,
// only UDP falls back to TCP
function upstreamTitle(item: { transport: string; settled: number; shown: { success: number; errors: number; rejected: number; throttled: number; tcp_fallbacks: number } }): string {
  const parts = [`成功 ${formatNumber(item.shown.success)}`, `错误 ${formatNumber(item.shown.errors)}`, `拒绝 ${formatNumber(item.shown.rejected)}`]
  if (item.transport === 'doh') parts.push(`限速 ${formatNumber(item.shown.throttled)}`)
  if (item.transport === 'udp') parts.push(`TCP 兜底 ${fallbackShare(item)}`)
  return parts.join('，')
}
// 长地址只在目录边界的「/」后面断行（同 JSON 视图的规矩），不从词中间断开
// Long addresses break only after a directory 「/」 (the JSON view's rule), never inside a word
const breakable = softBreakParts

// ---------- 三张分布卡：全是启动以来的累计，每行一个名字、「次数 · 占比」和一条细条 ----------
// ---------- Three distribution cards: all lifetime totals, each row a name, 「count · share」 and a bar ----------
// foot：数不准的地方照实写在卡片底下 / foot: where the counts cannot be exact, said under the rows
interface ShareCard { key: string; title: string; note: string[]; rows: ShareRow[]; empty: string; foot?: string }
// 请求分布按去向：每个请求只算在它最后停下的地方，主列表、规则组这种转交的列表不单列（见 request-destinations.ts）
// Request distribution by destination: each request counts only where it finally stopped; lists that hand requests on are not listed (see request-destinations.ts)
const destinations = computed(() => {
  const metrics = displayOverview.value?.metrics
  const read = routing.value
  if (!metrics || !read) return { rows: [], caveats: [] }
  return requestDestinations({ total: metrics.requests_total, hits: metrics.pipelines, matches: metrics.rules, pipelines: read.pipelines, model: read.model, names: read.names })
})
const destinationsEmpty = computed(() => {
  if (!overview.value) return '尚无数据'
  if (routingFailed.value) return '读不到配置，暂时分不出去向'
  return routing.value ? '还没有请求，有了以后在这里按去向列出。' : '正在读取配置'
})
const shareCards = computed<ShareCard[]>(() => [
  { key: 'pipelines', title: '请求分布', note: ['启动以来', '按去向'], rows: destinations.value.rows, foot: destinations.value.caveats.join('；'), empty: destinationsEmpty.value },
  { key: 'rcodes', title: '响应码分布', note: ['启动以来', '已得到结果的请求'], rows: rcodeDistribution(displayOverview.value?.metrics.upstreams ?? []), empty: '' },
  { key: 'cache', title: '缓存构成', note: ['启动以来', '命中按来源'], rows: displayOverview.value ? cacheComposition(displayOverview.value.metrics) : [], empty: '' },
])
// 请求分布一直在右栏；响应码和缓存构成空着时不出卡（说明的是一张不存在的表），有的和运行配置并成底下一排
// Request distribution always sits in the right column; empty response-code and cache cards are not drawn (they would describe a table that is not there), the rest share the bottom row with the running configuration
const pairCards = computed(() => shareCards.value.slice(1).filter((card) => card.rows.length))

// ---------- 规则命中：按执行次数降序 ----------
const rules = computed(() => [...(displayOverview.value?.metrics.rules ?? [])].sort((left, right) => right.count - left.count))

// ---------- 当前运行配置 ----------
const configTag = computed(() => {
  if (!overview.value) return { label: '未运行', tone: '' }
  if (runtimeUnavailable.value) return { label: '运行快照', tone: '' }
  // 改过的设置还要重启才生效时不说「已生效」，和配置页的提示条一致 / With changed settings still waiting for a restart it does not say 已生效, matching the config page's notice
  // 应用失败是红色，和配置页一样；待重启是琥珀色：两种轻重不同，不靠三个字分 / A failed apply is red as on the config page and
  // 待重启 amber: two different weights, not told apart by three characters alone
  const tag = !overview.value.active_config.last_reload.success ? { label: '应用失败', tone: 'err' }
    : overview.value.active_config.restart_pending?.length ? { label: '待重启', tone: 'warn' } : { label: '已生效', tone: 'ok' }
  // 连不上面板时这是上次读到的结论：照写，但不上色，和页头的「状态未知」一致 / While the panel is unreachable this is the last-read verdict: still written, but uncoloured, matching 状态未知 in the header
  return panelDown.value ? { ...tag, tone: '' } : tag
})

// ---------- 查询排行 ----------
const statsWindowKey = computed({
  get: () => String(statsWindow.value),
  set: (value: string) => { void setStatsWindow(Number(value)) },
})
const statsWindowItems = computed(() => statsWindows.map((item) => ({ value: String(item.value), label: item.label, disabled: runtimeControlsDisabled.value })))
// 时段跟着手上这份数据的窗口写，不跟着刚点的那一档：新窗口的数据到了才换
// The period follows the window of the data in hand, not the option just pressed: it changes when the new window's data arrives
// 和上游状态、平均延迟同一种说法（一小时写「最近一小时」）；手上是快照（KixDNS 停了、读不到，或者排行读到的就是快照）时一样从快照往前说
// Told as upstream status and mean latency tell it (one hour reads 最近一小时); with a snapshot in hand (KixDNS stopped or unreadable,
// or the rankings read being a snapshot themselves) it counts back from the snapshot likewise
const statsWindowLabel = computed(() => recentWindowLabel(displayStats.value?.window_seconds ?? statsWindow.value, snapshotData.value || displayStats.value?.live === false))
// 排行里的域名可以在「.」前面折行，长域名不再从字母中间断开；客户端地址照旧按通用规则 / Ranked domains may wrap before a dot, so a long one never splits inside a label; client addresses keep the general rule
const rankedParts = (group: string, name: string): string[] => (group === 'domains' ? name.split(/(?=\.)/) : breakable(name))
const rankingGroups = [
  { id: 'clients', title: '客户端排行', description: '按来源地址聚合', empty: '当前窗口暂无客户端数据' },
  { id: 'domains', title: '请求域名排行', description: '按查询次数', empty: '当前窗口暂无域名数据' },
] as const

// 页头和「当前运行配置」写面板的配置版本号（和配置页、历史版本一致），不写内核自己的代次 / The header and 当前运行配置 show the panel's version number (as the config page and history do), not the kernel's own generation
const versions = ref<ConfigVersion[]>([])
const runningVersion = computed(() => runningVersionId(overview.value?.active_config.sha256, versions.value))
// 定时刷新遇到正在进行的读取就搭车；清空缓存这类改动之后要的是改动以后的数据，必须重新发（fresh），改动之前发出的那次晚回来也不盖掉
// （和查询排行的 loadStats 一样，每次读编一个号，只收最新那次的）
// A timed refresh rides along with a read in progress; after a change such as clearing the cache the data must come from after it, so
// a new read is sent (fresh) and one sent before the change cannot overwrite it when it lands late (each read gets a number and only
// the latest is kept, as loadStats does for the rankings)
let loadRequest = 0
function load(silent = false, fresh = false): Promise<void> {
  if (pendingLoad && !fresh) return pendingLoad
  if (!silent) refreshing.value = true
  requesting.value = true
  const request = ++loadRequest
  pendingLoad = (async () => {
    const [overviewResult, serviceResult, versionsResult] = await Promise.allSettled([
      apiRequest<Overview>('/api/v1/overview'),
      apiRequest<ServiceStatus>('/api/v1/service'),
      apiRequest<ConfigVersions>('/api/v1/config/versions'),
    ])
    if (request !== loadRequest) return
    // 历史版本只用来对出正在运行的是哪个版本；读不到时沿用上一次的 / The history only serves to name the running version; on failure the previous list stays
    if (versionsResult.status === 'fulfilled') versions.value = versionsResult.value.versions
    if (overviewResult.status === 'fulfilled') {
      overview.value = overviewResult.value
      // 和配置页一样：连着两次读到活着才算回来，「启动失败」那条提示才收 / As on the config page: back takes two live reads in a
      // row, and only then does the 启动失败 toast go
      const unit = serviceResult.status === 'fulfilled' ? serviceResult.value.active_state : null
      noteRead(overviewResult.value.live, unit ? ['inactive', 'failed'].includes(unit) : overviewResult.value.service_active === false)
      overviewError.value = ''
      loadedAt.value = Date.now()
    } else overviewError.value = errorMessage(overviewResult.reason)
    if (serviceResult.status === 'fulfilled') {
      service.value = serviceResult.value
      serviceError.value = ''
    } else serviceError.value = errorMessage(serviceResult.reason)
  })().finally(() => {
    // 后面又发了一次：收尾归它 / A later read was sent: winding up is its job
    if (request !== loadRequest) return
    loading.value = false
    refreshing.value = false
    requesting.value = false
    pendingLoad = null
  })
  return pendingLoad
}

// 每次请求编一个号，只收最新那次的结果：切窗口、清空之后，还在路上的旧请求回来也不会盖掉新数据。
// 定时刷新遇到正在进行的请求就搭车；切窗口、清空要的是新数据，必须重新发。
// Each request gets a number and only the latest one's result is kept: after switching windows or clearing, an older request
// still in flight cannot overwrite the new data. A timed refresh rides along with a request in progress; switching windows and
// clearing need fresh data and always send their own.
let statsRequest = 0
function loadStats(silent = false, fresh = false): Promise<void> {
  if (!statsSupported.value) {
    // 能力没了（换回了旧内核）：在路上的请求一并作废 / The capability is gone (an older kernel): requests in flight are void too
    statsRequest += 1
    stats.value = null
    statsError.value = ''
    statsLoading.value = false
    pendingStatsLoad = null
    return Promise.resolve()
  }
  if (pendingStatsLoad && !fresh) return pendingStatsLoad
  if (!silent) statsLoading.value = true
  const request = ++statsRequest
  const load = apiRequest<QueryStatsSnapshot>(`/api/v1/stats/top?window=${statsWindow.value}&limit=10`)
    .then((result) => {
      if (request !== statsRequest) return
      stats.value = result
      statsError.value = ''
    })
    .catch((error: unknown) => {
      if (request === statsRequest) statsError.value = errorMessage(error)
    })
    .finally(() => {
      if (request !== statsRequest) return
      statsLoading.value = false
      pendingStatsLoad = null
    })
  pendingStatsLoad = load
  return load
}

async function refreshAll(): Promise<void> {
  await load()
  await loadStats()
}
// 停着的时候在说它停着的地方就能启动，不用先去系统页 / Start it right where the page says it is stopped, without a trip to the system page
const { starting, start } = useServiceStart()
async function startService(): Promise<void> {
  // 等完先重读（见下面登记的重读），再说结果：起不来时概览的提示条先说，不另弹提示；服务状态也是重读的那份，不拿启动时那份盖掉
  // Read again after the wait (the read registered below), before the outcome is said: not coming up, the overview's notice says
  // it first with no toast; the service state is the one read again, not overwritten by the one the start returned
  if (await start()) await loadStats(true)
}
// 不管是哪一页发起的启动、重启、退回，结束时概览先重读再说结果 / Whichever page sent the start, restart or rollback, the overview
// reads again when it ends, before the outcome is said
// 不搭还在路上的那次读：它可能是在服务端看出起不来之前发的 / Not riding on a read still out: it may have been sent before the
// server saw it not coming up
const stopReading = readBeforeTelling(async () => { await pendingLoad?.catch(() => undefined); await load(true) })
// 提示条在说起不来：别处带来的「启动失败」提示收起，这一页等出来的也不另弹 / The notice says it does not come up: a 启动失败 toast
// brought from elsewhere is dismissed, and one this page waited out is not raised
watch(() => notice.value?.title === 'KixDNS 启动失败', (shown) => { downShownHere.value = shown }, { immediate: true, flush: 'sync' })
onBeforeUnmount(() => { downShownHere.value = false })

async function setStatsWindow(windowSeconds: number): Promise<void> {
  if (statsWindow.value === windowSeconds) return
  statsWindow.value = windowSeconds
  await loadStats(false, true)
}

async function clearQueryStats(): Promise<void> {
  // 排行是统计数据，清掉之后重新累计即可，不是不可逆的破坏，所以不用红色。
  if (!await confirm.ask({
    title: '清空查询排行',
    body: '当前窗口的客户端和请求域名统计会被清零，之后重新累计。解析行为和缓存都不受影响。',
    confirmLabel: '清空排行',
  })) return
  statsClearing.value = true
  try {
    await apiRequest<StatsClearResult>('/api/v1/stats/clear', { method: 'POST' })
    toast.success('查询排行已清空')
    await loadStats(true, true)
  } catch (error) {
    toast.error(errorMessage(error))
  } finally {
    statsClearing.value = false
  }
}

async function flushCache(): Promise<void> {
  if (!await confirm.ask({
    title: '清空缓存',
    body: `${formatNumber(displayOverview.value?.metrics.cache_entries ?? 0)} 条缓存会被丢弃。接下来一小段时间里这些域名要重新向上游查询，响应会变慢；解析结果本身不受影响。`,
    confirmLabel: '清空缓存',
  })) return
  flushing.value = true
  try {
    const result = await apiRequest<CacheFlushResult>('/api/v1/cache/flush', { method: 'POST' })
    // 说的是刚才确认框里那个数（回答缓存）：规则缓存是内部的，加进来两个数就对不上；操作审计里两个都记着
    // The number just confirmed (the answer cache): the rule cache is internal and adding it made the two numbers disagree; the audit detail keeps both
    toast.success(`已清空 ${formatNumber(result.response_entries_before)} 条缓存`)
    // 清空之前发出的定时刷新不算数 / A timed refresh sent before the clear does not count
    await load(true, true)
  } catch (error) {
    toast.error(errorMessage(error))
  } finally {
    flushing.value = false
  }
}

// 传输方式和配置页的协议名写法一致（UDP、TCP+UDP、DoH），不显示接口里的小写机器值
// Transports read like the config page's protocol names (UDP, TCP+UDP, DoH) rather than the API's lowercase machine values
const TRANSPORT_LABELS: Record<string, string> = { udp: 'UDP', tcp: 'TCP', tcp_udp: 'TCP+UDP', doh: 'DoH', dot: 'DoT', doq: 'DoQ', h3: 'DoH3' }
function transportLabel(transport: string): string { return TRANSPORT_LABELS[transport] ?? transport }

const SPARK_WIDTH = 260
const SPARK_HEIGHT = 56

/**
 * 曲线覆盖多久就说多久，而且这句话只替曲线说。写死「近 24 小时」而实际只攒了
 * 三小时，是把「还没攒够」说成了「这就是一天的量」。
 *
 * 旁边那个大数字不归它管。那是启动以来的累计，名称写明了「启动以来」，和它下面的成功率
 * 算的是同一段账。我曾让大数字跟着曲线走，于是「近 1 小时请求」底下紧跟着一行
 * 按累计算出来的完成率——两个口径挤在同一处，读者没有任何线索能看出来。
 *
 * The caption states the period the curve actually covers, and it speaks only
 * for the curve. Writing "last 24 hours" while three hours have been collected
 * would present "not enough data yet" as a full day's volume.
 *
 * The headline figure beside it is not its business: it is the lifetime total,
 * named 启动以来, on the same clock as the success rate beneath it. Making the
 * headline follow the curve once put "requests in the last hour" directly above a
 * completion rate computed over the entire run — two different periods in one
 * place, with nothing to tell the reader they differ.
 */
const trendWindow = computed(() => {
  const trend = displayOverview.value?.trend
  if (!trend || trend.points.length === 0) return ''
  const bucket = trend.bucket_seconds || 3600
  const seconds = trend.points.length * bucket
  // 不满一小时就按分钟说。四舍五入到小时会把 25 分钟说成「近 0 小时」，
  // 或者更糟，说成「近 1 小时」——把刚开机说成已经跑满一小时。
  // Below an hour the caption counts minutes: rounding to hours would render 25
  // minutes as "last 0 hours" or, worse, "last 1 hour", presenting a panel just
  // started as one that has run a full hour.
  const hours = Math.round(seconds / 3600)
  const span = seconds >= 24 * 3600 ? ' 24 小时' : seconds < 3600 ? ` ${Math.max(1, Math.round(seconds / 60))} 分钟` : hours === 1 ? '一小时' : ` ${hours} 小时`
  // 采样停了（KixDNS 停了、读不到）：曲线到最后一次采样就没了，时段写「截至那一刻的…」，不说「最近」
  // Sampling stopped (KixDNS stopped or could not be read): the curve ends at its last sample, so the period reads 「截至 that
  // moment 的…」 instead of 最近
  if (lastIsNow.value) return `最近${span}`
  return `截至 ${clock(trendEnd(trend)! * 1000, false)} 的${span}`
})

const trendPending = computed(() => {
  // 没运行过就没有采样可说；「启动后会怎样」页顶提示已经说了，这里和大数字一样只写「尚无数据」
  // Never run means nothing sampled; the page notice already says what starting will do, so this reads 尚无数据 like the figure
  if (!overview.value) return '尚无数据'
  const trend = displayOverview.value?.trend
  if (!trend || trend.points.length === 0) return '面板刚开始采样，一两分钟后显示请求量趋势'
  return '再过一会儿就能画出趋势，面板每分钟采样一次'
})

const spark = computed(() => {
  const points = displayOverview.value?.trend.points ?? []
  // 一个点连不成线，交回 null 让模板去说明原因。
  if (points.length < 2) return null
  return sparkline(points.map((point) => point.requests), SPARK_WIDTH, SPARK_HEIGHT)
})
// 最后一个桶是不是正在进行的这一小时：按 KixDNS 在不在跑和最后一次采样在哪一刻说，不按最后一个桶离现在多远（见 trendIsLive）；
// 「截至」、两张图的读屏说法、柱图右端都跟着它
// Whether the last bucket is the hour still in progress: told from whether KixDNS runs and when the last sample was, not from how old the
// last bucket is (see trendIsLive); 截至, both charts' labels and the bar chart's right end follow it
const lastIsNow = computed(() => {
  const view = displayOverview.value
  return Boolean(view) && trendIsLive(view!.trend, runtimeState.value === 'live', view!.captured_at_unix)
})
// 最后一个桶还没攒满（正在进行的这一小时，或者停了以后只采到停下之前那一段）：最后一段画成虚线、最后一根柱子画淡，读者不会把它读成
// 流量骤降（见 lastBucketUnfinished）
// The last bucket is not full yet (the hour in progress, or after a stop only the part before it): the last segment is dashed and the
// last bar faint, so it never reads as traffic collapsing (see lastBucketUnfinished)
const lastUnfinished = computed(() => {
  const view = displayOverview.value
  return Boolean(view) && lastBucketUnfinished(view!.trend, lastIsNow.value)
})
const sparkPaths = computed(() => {
  const curve = spark.value?.curve ?? ''
  const parts = curve.split(' C')
  if (!lastUnfinished.value || parts.length < 3) return { solid: curve, live: '' }
  const end = parts.at(-2)!.match(/-?[\d.]+/g)!.slice(-2)
  return { solid: parts.slice(0, -1).join(' C'), live: `M${end[0]},${end[1]} C${parts.at(-1)}` }
})
// 曲线的量级：最忙那个桶的请求数，写在柱图的标题行右端 / The curve's magnitude: the busiest bucket's requests, at the right end of the bar chart's title row
const sparkPeak = computed(() => Math.max(0, ...(displayOverview.value?.trend.points ?? []).map((point) => point.requests)))
// 桶是一小时才叫「最忙一小时」，否则说「最忙时段」；柱图卡同样，一小时一根才叫「每小时查询」，面板刚开始采样的头一天里桶只有几分钟，
// 叫「各时段查询」
// Only hourly buckets are called 最忙一小时; other bucket sizes say 最忙时段. The bar card likewise is 每小时查询 only with a bar per
// hour; in the panel's first day of sampling a bucket is a few minutes, and the card reads 各时段查询
const hourlyBuckets = computed(() => (displayOverview.value?.trend.bucket_seconds || 3600) === 3600)
const peakLabel = computed(() => (hourlyBuckets.value ? '最忙一小时' : '最忙时段'))
const barsTitle = computed(() => (hourlyBuckets.value ? '每小时查询' : '各时段查询'))

// ---------- 每小时查询：趋势的每个桶画一根柱，和上面的曲线是同一份采样 ----------
// ---------- Hourly queries: one bar per trend bucket, the same samples as the curve above ----------
// 两条虚线网格落在整数刻度上：取不超过峰值一半的那个「整」数（1、2、2.5、5 乘十的幂）作一格，画一格和两格；柱顶上方留 4%
// The two dashed gridlines sit on round values: the largest round number (1, 2, 2.5, 5 times a power of ten) not above half the peak is one step, drawn at one and two steps; 4% headroom above the tallest bar
function roundStep(value: number): number {
  if (value <= 0) return 0
  const base = 10 ** Math.floor(Math.log10(value))
  const mantissa = value / base
  return (mantissa >= 5 ? 5 : mantissa >= 2.5 ? 2.5 : mantissa >= 2 ? 2 : 1) * base
}
const barScale = computed(() => {
  const top = sparkPeak.value * 1.04
  const step = roundStep(sparkPeak.value / 2)
  return { top, lines: step ? [step, step * 2].map((value) => ({ value, share: value / top })) : [] }
})
const bars = computed(() => (displayOverview.value?.trend.points ?? []).map((point, index, points) => ({
  key: point.start_unix,
  share: barScale.value.top ? point.requests / barScale.value.top : 0,
  live: lastUnfinished.value && index === points.length - 1,
  title: `${clock(point.start_unix * 1000, false)} 起 ${formatNumber(point.requests)} 次`,
})))
// 网格的刻度值按万、亿缩写：这里只标量级，精确的数在柱子的提示和上面的卡里
// Gridline values abbreviate to 万 and 亿: they only give the scale; exact figures are in the bars' titles and the card above
function compactCount(value: number): string {
  const trim = (n: number) => String(Math.round(n * 10) / 10)
  if (value >= 1e8) return `${trim(value / 1e8)} 亿`
  if (value >= 1e4) return `${trim(value / 1e4)} 万`
  return formatNumber(value)
}

// 柱图大约有多宽，用来丢掉放不下的刻度字：手机是整张卡减去内边距；宽屏是左栏（版心最宽 1280，减右栏和 20 的间距）减去内边距
// Roughly how wide the bar chart is, for dropping axis labels that cannot fit: the card minus its padding on a phone; on wide screens the left column (the 1280 measure less the right column and the 20 gutter) minus the padding
const viewportWidth = ref(typeof window === 'undefined' ? 1440 : window.innerWidth)
const onViewportResize = () => { viewportWidth.value = window.innerWidth }
// 柱图实际有多宽：量柱子那一层（不含右边刻度那一栏）；还没量到时按版式估 / How wide the bars really are: measured on the bar layer (without the right-hand axis gutter); estimated from the layout until measured
const barsEl = ref<HTMLElement | null>(null)
const measuredBars = ref(0)
let barsObserver: ResizeObserver | null = null
watch(barsEl, (node) => {
  barsObserver?.disconnect()
  barsObserver = null
  if (!node || typeof ResizeObserver === 'undefined') return
  barsObserver = new ResizeObserver(() => { measuredBars.value = node.getBoundingClientRect().width })
  barsObserver.observe(node)
})
onBeforeUnmount(() => barsObserver?.disconnect())
const chartPixels = computed(() => {
  if (measuredBars.value > 0) return measuredBars.value
  const vw = viewportWidth.value
  if (vw < 641) return vw - 64
  const measure = Math.min(vw - 232 - 64, 1280)
  if (vw < 900) return measure - 40
  // 1280 起右栏是底排一张卡的宽，左栏 = (版心 − 两个卡距) × 2/3 + 一个卡距；以下右栏 360 / From 1280 the right column is one bottom card wide, so the left is (measure − two gaps) × 2/3 + one gap; below that the right column is 360
  if (vw >= 1280) return (measure - 40) * 2 / 3 + 20 - 40
  return measure - 360 - 20 - 40
})

// 柱图的时间刻度：本地整点，每 1/2/3/6 小时一个（最多四个），按时间落在所属那根柱子里的位置；右端写「现在 HH:MM」，
// 采样停了时右端写最后一次采样的时刻（和「截至」同一个），不让旧数据看起来像现在。放不下的刻度字直接去掉：会压住右端那个字的不要
// The bar chart's time ticks: local whole hours every 1/2/3/6 hours (at most four), each placed by time inside its bucket's bar;
// the right end reads 现在 HH:MM, or the last sample's moment once sampling has stopped (the same one as 截至) so old data never pass
// for now. A label that cannot fit is dropped: none may run into the right-end label
interface AxisTick { x: number; label: string; end?: boolean; start?: boolean }
const axisTicks = computed<AxisTick[]>(() => {
  const trend = displayOverview.value?.trend
  const points = trend?.points ?? []
  if (!trend || points.length < 2) return []
  const bucket = trend.bucket_seconds || 3600
  const first = points[0].start_unix
  const last = points[points.length - 1].start_unix
  const span = last - first
  if (span <= 0) return []
  const isNow = lastIsNow.value
  const endLabel = isNow ? `现在 ${clock(Date.now(), false)}` : clock(trendEnd(trend)! * 1000, false)
  const ticks: AxisTick[] = [{ x: 1, label: endLabel, end: true }]
  const stepHours = [1, 2, 3, 6].find((hours) => span / (hours * 3600) <= 4.5)
  if (!stepHours) return ticks
  const px = chartPixels.value
  let index = 0
  // 按本地时间一个整点一个整点地走：半小时时区里 UTC 的整点是本地的 H:30，按秒数加 3600 也会在夏令时那天错开一小时
  // Step through local whole hours: in a half-hour zone UTC's whole hours are local H:30, and adding 3600 seconds would drift by an
  // hour on a daylight-saving day
  const date = new Date(first * 1000)
  date.setMinutes(0, 0, 0)
  if (date.getTime() < first * 1000) date.setHours(date.getHours() + 1)
  for (; date.getTime() < (last + bucket) * 1000; date.setHours(date.getHours() + 1)) {
    const at = date.getTime() / 1000
    if (date.getHours() % stepHours !== 0) continue
    while (index + 1 < points.length && points[index + 1].start_unix <= at) index += 1
    const from = points[index].start_unix
    // 落在采样断档里的整点没有柱子可挂，不画 / A whole hour inside a sampling gap has no bar to hang on and is skipped
    if (at >= from + bucket) continue
    const x = (index + (at - from) / bucket) / points.length
    // 右端的「现在 HH:MM」（带日期的「MM/DD HH:MM」也一样）约 66 宽、整点字半宽约 17，中间再留 4：不到 88 就让开；只有「HH:MM」时 56
    // The right-end 「现在 HH:MM」 (or a dated 「MM/DD HH:MM」) is about 66 wide and a tick label half-width about 17, with 4 between:
    // under 88 the tick gives way; 56 for a bare 「HH:MM」
    if ((1 - x) * px < (endLabel.length > 5 ? 88 : 56)) continue
    // 字居中在它的时刻上；离左端不到 18 时改为从那里向右写，不越出卡片 / Centred on its moment; within 18 of the left end it runs rightward from there instead of passing the card edge
    ticks.push({ x, label: `${date.getHours()}:00`, start: x * px < 18 })
  }
  return ticks.sort((a, b) => a.x - b.x)
})

// 大数字独占一行，完整写出，不缩写成万/亿：读者拿到的应该是配置和日志里能对得上的那个数。
// The figure has a line of its own and is written in full, never as 万/亿: the reader should get the number they can match
// against the config and the logs.
const compactTotal = computed(() => {
  // 从没启动过就没有「启动以来」可数：写「—」，和三项小计一致 / Never started means nothing to count since start: —, as in the three sub-figures
  if (!overview.value) return '—'
  return formatNumber(overview.value.metrics.requests_total)
})

// 第一次读取还没结束就离开页面时，不能再装上定时器 / Leaving before the first read finishes must not install the timers afterwards
let unmounted = false
// 请求分布和规则命中要对上配置：内核名字（main、group-g1、rule-12）换成配置页上的叫法，请求分布还要知道每个 Pipeline 是转交还是转发。读一次配置，名字、模型和内核 Pipeline 一起留着
// The distribution and the hits table follow the config: kernel names (main, group-g1, rule-12) take the config page's names, and the
// distribution needs to know which pipelines hand requests on and which forward. The config is read once; names, model and kernel pipelines are kept together
const routing = shallowRef<{ names: TraceNames; model: Model; pipelines: KernelPipeline[] } | null>(null)
const routingFailed = ref(false)
const names = computed(() => routing.value?.names ?? null)
async function loadNames(): Promise<void> {
  try {
    const content = (await apiRequest<ConfigDocument>('/api/v1/config')).content
    const model = readConfig(content).model
    routing.value = { names: traceNames(model), model, pipelines: Array.isArray(content.pipelines) ? (content.pipelines as KernelPipeline[]) : [] }
    routingFailed.value = false
  } catch { routing.value = null; routingFailed.value = true }
}
const hitName = (label: string, pipeline: string) => names.value?.rule(label, pipeline) ?? null
const pipelineName = (id: string) => names.value?.pipeline(id) ?? null
// 上游组和规则自带的转发 Pipeline 里那条规则（和 Pipeline 同名）不单列：它数的就是转进来的请求，和跳过去的那条规则重复
// The rule inside an upstream group's or a rule's own forward pipeline (named after the pipeline) is not listed: it counts the requests sent there, repeating the rule that jumped
const hitRows = computed(() => rules.value.filter((rule) => !names.value?.plumbing(rule.rule, rule.pipeline)))

// ---------- 点进查询日志 / into the query log ----------
// 上游、去向、规则、排行的每一行都能点：查询日志打开时筛选已经带好。整行可点，用一层盖在行上的链接，行本身的排版不动；
// 内核不支持查询日志时不出这层。
// Every row of upstreams, destinations, rules and rankings opens the query log with the filter already set. The whole row is the
// target, through a link laid over it, so the row's own layout is untouched; without kernel support there is no link.
const logLinks = computed(() => Boolean(overview.value?.health?.capabilities.includes('querylog_v1')))
const upstreamLog = (upstream: string) => ({ path: '/logs', query: { upstream } })
const destinationLog = (key: string) => ({ path: '/logs', query: { dest: routing.value ? destinationOfRow(key, routing.value.model) : undefined } })
// 内核把拆开的规则记成「名字#N」，查询日志按规则认，不分是哪一段 / The kernel records split rules as name#N; the query log matches the rule, whichever part
const ruleLog = (rule: RuleCount) => ({ path: '/logs', query: { rule: rule.rule.replace(/#\d+$/, ''), in: rule.pipeline, phase: rule.phase === 'response' ? 'response' : undefined } })
// 排行里的域名按域名本身筛（qname），不当搜索词：搜「t.co」也会搜出 microsoft.com / A ranked domain filters on the name itself (qname),
// not as a search term: searching 「t.co」 would also find microsoft.com
// 智能流控：内核太旧没有这些指标时不出卡；开着时按最近一小时（或启动以来）算 / Flow control: no card when the kernel is too old to report it; when on, counted over the
// recent hour (or since the start)
const flow = computed(() => {
  const metrics = displayOverview.value?.metrics.flow
  if (!metrics) return null
  return { on: metrics.enabled, view: flowView(metrics, recentWindow.value, snapshotData.value) }
})
const flowTag = computed(() => {
  if (!flow.value) return { label: '', tone: '' }
  if (!flow.value.on) return { label: '未开启', tone: '' }
  const { period, total } = flow.value.view
  return total ? { label: `${period}拦了 ${formatNumber(total)} 次`, tone: 'warn' } : { label: `${period}没拦过`, tone: 'ok' }
})
const FLOW_SETTINGS = { path: '/config', query: { section: 'settings', group: 'flow-control' } }
const rankingLog = (group: 'clients' | 'domains', name: string) => ({ path: '/logs', query: group === 'clients' ? { client: name } : { qname: name } })
// 配置写进了新版本（包括离开配置页以后才落地的保存）：马上重读，页头和「当前运行配置」不和「版本 #N 已生效」对不上
// A new config version was written (including a save that landed after leaving the config page): re-read at once, so the header and the running-config card match 「版本 #N 已生效」
// 正在读的那一次可能是保存落地之前发出的：等它读完再读一次，不拿它的旧结果充数 / A read already in flight may predate the save: wait for it, then read again instead of reusing its stale answer
const onConfigWritten = () => {
  if (unmounted) return
  void loadNames()
  void Promise.resolve(pendingLoad).then(() => { if (!unmounted) void load(true) })
}
onMounted(async () => {
  void loadNames()
  window.addEventListener('resize', onViewportResize, { passive: true })
  window.addEventListener(CONFIG_WRITTEN_EVENT, onConfigWritten)
  await load()
  await loadStats()
  if (unmounted) return
  timer = window.setInterval(() => void load(true), 15000)
  statsTimer = window.setInterval(() => void loadStats(true), 60000)
})
// 刚连上、还没连着两次读到时每 5 秒读一次：起不来的循环里碰上一次短暂应答，不写 15 秒「运行中」
// Every 5 seconds while reachable but not yet seen twice in a row: one brief answer inside a loop that never comes up does not
// read 运行中 for 15 seconds
let confirmTimer: number | undefined
watch(backUnconfirmed, (on) => {
  window.clearInterval(confirmTimer)
  confirmTimer = on && !unmounted ? window.setInterval(() => void load(true), 5000) : undefined
}, { immediate: true })
// 连上面板后马上重读，不等下一次 15 秒的定时刷新 / Once the panel answers again re-read at once instead of waiting for the next 15-second tick
watch(panelDown, (now, before) => { if (before && !now && !unmounted) { void loadNames(); void load(true); void loadStats(true) } })
onBeforeUnmount(() => {
  window.removeEventListener('resize', onViewportResize)
  window.removeEventListener(CONFIG_WRITTEN_EVENT, onConfigWritten)
  unmounted = true
  window.clearInterval(timer)
  window.clearInterval(statsTimer)
  window.clearInterval(confirmTimer)
  stopReading()
})
</script>

<template>
  <div class="page overview-page">
    <UiPageHeader class="overview-heading" title="概览">
      <template #meta>
        <!-- 事实行：标签在上、值在下，一项一件事；宽屏排成一行，手机两项一行
             The facts row: label over value, one thing per item; one line on wide screens, two per line on a phone -->
        <div v-if="service || displayOverview" class="ui-facts overview-facts">
          <div>
            <span class="ui-lbl">状态</span>
            <b :title="service?.unit"><span class="ui-dot" :class="{ 'ui-dot--warn': headTone === 'warn', 'ui-dot--err': headTone === 'err', 'ui-dot--off': headTone === 'off' }" aria-hidden="true"></span>{{ panelDown ? '未知' : headLabel }}<small v-if="unusualServiceState && !panelDown" class="ui-mono">{{ unusualServiceState }}</small></b>
          </div>
          <div v-if="metaTail === 'live' && overview && !panelDown"><span class="ui-lbl">已运行</span><b>{{ formatDuration(overview.health.uptime_seconds) }}</b></div>
          <div v-else-if="metaTail === 'snapshot'"><span class="ui-lbl">快照</span><b>{{ snapshotLabel }}</b></div>
          <div v-if="overview && runningVersion !== null"><span class="ui-lbl">配置版本</span><b>#{{ runningVersion }}</b></div>
          <div v-if="upstreamFact.length"><span class="ui-lbl">上游</span><b><UiDotText :parts="upstreamFact" /></b></div>
          <div v-if="metaTail === 'live'" class="overview-meta-time"><span class="ui-lbl">更新于</span><b>{{ updatedLabel }}</b></div>
        </div>
        <!-- 手机上一行说完：状态、已运行、配置版本，和配置页的页头一样 / On phones one line says it all: state, uptime, config version, as on the config page -->
        <span v-if="service || displayOverview" class="ui-ph__lead ui-ph__phone"><span class="ui-dot" :class="{ 'ui-dot--warn': headTone === 'warn', 'ui-dot--err': headTone === 'err', 'ui-dot--off': headTone === 'off' }" aria-hidden="true"></span><UiDotText :parts="[headLabel, ...(metaTail === 'live' && overview && !panelDown ? [`已运行 ${formatDuration(overview.health.uptime_seconds)}`] : metaTail === 'snapshot' ? [`快照 ${snapshotLabel}`] : []), ...(runningVersion !== null ? [`版本 #${runningVersion}`] : [])]" /></span>
        <span v-else-if="loading" class="sk ui-ph__sk overview-skeleton-meta" role="status" aria-label="读取服务状态"></span>
        <span v-else-if="panelDown" class="ui-ph__lead"><span class="ui-dot ui-dot--off" aria-hidden="true"></span>状态未知</span>
        <span v-else>服务状态暂不可用</span>
      </template>
      <template #actions>
        <button class="ui-btn ui-btn--secondary ui-btn--icon" type="button" title="刷新" aria-label="刷新" :disabled="requesting || statsLoading || panelDown" @click="refreshAll">
          <RefreshCw :size="16" :class="{ spin: refreshing || statsLoading }" aria-hidden="true" />
        </button>
      </template>
    </UiPageHeader>

    <!-- 页级提示一次只一条：结论、原因（读取错误写在这里）、最多一个动作 -->
    <div v-if="notice" class="ui-notice overview-notice" :class="[notice.tone === 'warn' ? '' : `ui-notice--${notice.tone}`, { 'overview-notice--phone': notice.phoneOnly }]" :role="notice.tone === 'err' ? 'alert' : 'status'">
      <component :is="notice.icon" :size="16" aria-hidden="true" />
      <span>{{ notice.title }}</span>
      <!-- 原因里可能有设置名单：标点后能断，WebKit 上不从名字中间切 / The reason may list settings: breaks after punctuation, so WebKit
           does not cut a name -->
      <small v-if="notice.reason"><GlueText :text="notice.reason" breaks /></small>
      <button v-if="notice.action === 'retry'" class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" type="button" :disabled="requesting" @click="refreshAll">重试</button>
      <RouterLink v-else-if="notice.action === 'config'" class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" to="/config">管理配置</RouterLink>
      <!-- 退回、写进配置文件在设置分区的提示条里，和诊断页同一个去处 / Rolling back and writing into the file are in the settings
           section's notice, the same place diagnostics goes -->
      <RouterLink v-else-if="notice.action === 'fix'" class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" to="/config?section=settings">去配置页</RouterLink>
      <!-- 启动失败的原因在运行日志里，直接打开那一页签（日志页默认是查询日志） / Why it failed to start is in the runtime log, so that tab opens directly (the logs page defaults to the query log) -->
      <RouterLink v-else-if="notice.action === 'logs'" class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" to="/logs?view=runtime">查看日志</RouterLink>
      <button v-else-if="notice.action === 'start'" class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" type="button" :disabled="starting" :aria-busy="starting || undefined" @click="startService"><span v-if="starting" class="ui-spin" aria-hidden="true"></span>启动 KixDNS</button>
    </div>

    <KernelNotes v-for="note in kernelNotes" :key="note.title" :note="note" />

    <!-- 读取失败又没有任何数据时不出页签：下面没有可切换的东西 / No tabs when reading failed with no data at all: there is nothing to switch between -->
    <UiTabs v-if="loading || displayOverview" v-model="activeView" class="overview-tabs" :items="views" label="概览视图" id-prefix="overview" />

    <!-- 骨架的分块照抄结果版式：左栏两张图卡、右栏两张列表卡。尺寸对不上，数据到达时整页会跳。
         The skeleton copies the result's blocks: two chart cards on the left, two list cards on the right. Mismatched sizes make the page jump when data arrives. -->
    <div v-if="loading" class="overview-skeleton" role="status" aria-label="正在读取运行数据">
      <div class="overview-skeleton-col"><i class="sk overview-skeleton-stat"></i><i class="sk overview-skeleton-bars"></i></div>
      <div class="overview-skeleton-col"><i class="sk overview-skeleton-list"></i><i class="sk overview-skeleton-list"></i></div>
    </div>
    <!-- 换页签：高度平滑变过去，内容淡入 / Another tab: the height eases over and the content fades in -->
    <div v-else-if="displayOverview" v-swap.block="activeView">
      <section id="overview-panel-runtime" v-show="activeView === 'runtime'" class="overview-view" role="tabpanel" aria-labelledby="overview-tab-runtime" tabindex="0">
        <div class="overview-grid" :class="{ 'is-empty': !overview }">
          <div class="overview-col">
            <!-- 最重要的数字独占一张卡并带趋势。这一页第一眼该回答的只有一个问题：在变好还是变坏。
                 The number that matters most has a card of its own with its trend: the page's first question is whether things are getting better or worse. -->
            <section class="ui-card overview-card overview-card--volume" aria-label="查询量">
              <div class="overview-card-head">
                <h2 class="ui-card__label ui-dots"><span>查询量</span><span v-if="overview">启动以来</span></h2>
                <!-- 曲线自带时段说明。这句话只说明曲线，不去动旁边那个累计数字。 -->
                <span v-if="spark" class="overview-card-note overview-trend-label">{{ trendWindow }} <b>{{ formatNumber(displayOverview.trend.total) }}</b> 次</span>
              </div>
              <p class="overview-total"><strong class="overview-total-value"><UiNumber :value="compactTotal" /></strong><small v-if="overview">次</small></p>
              <!-- 三项小计共用两行（名称、数），细线隔开；只有延迟的时段和卡不同，它自己写 / Three sub-figures on two shared rows (name, figure) between hairlines; only latency's period differs from the card's, so it names it -->
              <dl class="overview-subs">
                <div><dt class="ui-lbl">成功率</dt><dd><UiNumber v-if="finishedTotal" :value="formatPercent(finishedShare(displayOverview.metrics.requests_finished.completed))" /><template v-else>—</template></dd></div>
                <div><dt class="ui-lbl">缓存命中</dt><dd><UiNumber v-if="cacheLookups" :value="formatPercent(cacheHitRate)" /><template v-else>—</template></dd></div>
                <div><dt class="ui-lbl ui-dots"><span>平均延迟</span><span v-if="speed">{{ speed.period }}</span></dt><dd><template v-if="speed"><UiNumber :value="speed.average.figure" /> <small>{{ speed.average.unit }}</small></template><template v-else>—</template></dd></div>
              </dl>
              <!-- 曲线贴着卡片的左右和底边；没攒满的最后一个桶（正在进行的这一小时，或停下之前那一段）画成虚线 / The curve runs to the card's left, right and bottom edges; an unfinished last bucket (the hour in progress, or the part before a stop) is dashed -->
              <div v-if="spark" class="overview-spark-box">
                <svg class="overview-spark" :viewBox="`0 0 ${SPARK_WIDTH} ${SPARK_HEIGHT}`" preserveAspectRatio="none" role="img" :aria-label="trendWindow + '请求量趋势'">
                  <defs><linearGradient id="overview-spark-fill" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="currentColor" stop-opacity=".22" /><stop offset="1" stop-color="currentColor" stop-opacity="0" /></linearGradient></defs>
                  <path class="overview-spark-area" :d="spark.curveArea" />
                  <path class="overview-spark-line" :d="sparkPaths.solid" />
                  <path v-if="sparkPaths.live" class="overview-spark-line overview-spark-line--live" :d="sparkPaths.live" />
                </svg>
              </div>
              <!-- 说清楚缺的是什么：缺的从来不是采样次数，是还没攒够能连成线的时间。 -->
              <p v-else class="overview-spark-pending">{{ trendPending }}</p>
            </section>

            <!-- 每小时查询：同一份采样按桶画柱；最后一根没攒满（正在进行的这一小时，或停下之前那一段）时画淡。卡片撑到和右栏一样高，柱图跟着长高
                 Hourly queries: the same samples drawn as one bar per bucket; an unfinished last bar (the hour in progress, or the part before a stop) is drawn faint. The card stretches to the right column's height and the chart grows with it -->
            <section class="ui-card overview-card overview-card--bars" :aria-label="barsTitle">
              <div class="overview-card-head">
                <h2 class="ui-card__label">{{ barsTitle }}</h2>
                <span v-if="sparkPeak" class="overview-card-note">{{ peakLabel }} <b>{{ formatNumber(sparkPeak) }}</b> 次</span>
              </div>
              <div v-if="bars.length" class="overview-bars" role="img" :aria-label="`${trendWindow}${barsTitle}量`">
                <div class="overview-bars-plot">
                  <div ref="barsEl" class="overview-bars-cols">
                    <i v-for="bar in bars" :key="bar.key" :class="{ 'is-live': bar.live }" :style="{ height: `${bar.share * 100}%` }" :title="bar.title"></i>
                  </div>
                  <span v-for="line in barScale.lines" :key="line.value" class="overview-bars-line" :style="{ bottom: `${line.share * 100}%` }"><i>{{ compactCount(line.value) }}</i></span>
                </div>
                <div class="overview-bars-axis" aria-hidden="true"><span v-for="tick in axisTicks" :key="tick.label" :class="{ 'is-end': tick.end, 'is-start': tick.start }" :style="{ left: `${tick.x * 100}%` }">{{ tick.label }}</span></div>
              </div>
              <p v-else class="overview-spark-pending">{{ trendPending }}</p>
            </section>
          </div>

          <div class="overview-col overview-col--side">
            <!-- 手动刷新时上游状态变淡；每 15 秒的定时刷新数据不动（全站约定） / Upstream status fades on a manual refresh only; timed refreshes leave the data still (site convention) -->
            <!-- 每个上游一行：状态点、地址、传输方式，右端是平均耗时，下面一行成功率和响应次数。不画耗时细条：耗时的数已经在右端，细条只是把它再画一遍。
                 一行里只允许一个告警色：成功率染色，耗时本身不染。
                 One row per upstream: status dot, address, transport, the average latency at the right end, then a line with the success rate and responses. No latency bar: the figure is already at the right end and a bar only draws it again. One warning colour per row: the rate is coloured; the latency itself is not. -->
            <section class="ui-card overview-card overview-card--upstreams" :class="{ 'is-refreshing': refreshing }" aria-label="上游状态">
              <div class="overview-card-head">
                <h2 class="ui-card__label">上游状态</h2>
                <span v-if="upstreamRows.length" class="overview-card-note">{{ ledgerPeriod }}</span>
              </div>
              <div v-if="upstreamRows.length" class="overview-rows">
                <div v-for="item in upstreamRows" :key="upstreamKey(item)" class="overview-row" :class="{ 'ov-jumps': logLinks }" :title="upstreamTitle(item)">
                  <RouterLink v-if="logLinks" class="ov-jump" :to="upstreamLog(item.upstream)" :aria-label="`在查询日志里看问过 ${item.upstream} 的查询`" :title="upstreamTitle(item)" />
                  <span class="overview-row-name ov-jump-name">
                    <i class="ui-dot overview-dot" :class="`overview-dot--${item.health}`" role="img" :aria-label="healthLabel(item.health)"></i>
                    <!-- 地址最后一段和传输标签绑在一起折行，标签不会单独落到下一行 / The address's last segment and the transport tag wrap together, so the tag never drops to a line of its own -->
                    <span class="overview-address"><template v-for="(part, index) in breakable(item.upstream).slice(0, -1)" :key="index">{{ part }}<wbr /></template><span class="overview-address-tail"><span class="overview-address-end">{{ breakable(item.upstream).at(-1) }}</span><span class="overview-row-tag">{{ transportLabel(item.transport) }}</span></span></span>
                  </span>
                  <span class="overview-row-value">{{ hasLatency ? formatLatency(item.shown.avg_latency_ms) : formatPercent(upstreamSuccessRate(item.shown)) }}</span>
                  <p class="overview-row-sub ui-dots"><span v-if="hasLatency">成功率 <b :class="`overview-text--${item.health}`">{{ formatPercent(upstreamSuccessRate(item.shown)) }}</b></span><span>{{ formatNumber(item.settled) }} 次响应</span></p>
                </div>
              </div>
              <p v-else class="overview-empty">{{ overview ? '还没有请求转发到上游，转发后在这里按上游列出。' : '尚无数据' }}</p>
            </section>

            <!-- 请求分布：名字、「次数 · 占比」、细条；空着时不写时段和口径（说明的是一张不存在的表）
                 Request distribution: name, 「count · share」, bar; empty, it drops its period note (it would describe a table that is not there) -->
            <section v-for="card in shareCards.slice(0, 1)" :key="card.key" class="ui-card overview-card overview-card--share" :aria-label="card.title">
              <div class="overview-card-head">
                <h2 class="ui-card__label">{{ card.title }}</h2>
                <span v-if="card.rows.length" class="overview-card-note"><UiDotText :parts="card.note" /></span>
              </div>
              <div v-if="card.rows.length" class="overview-rows">
                <div v-for="row in card.rows" :key="row.key" class="overview-row" :class="{ 'ov-jumps': logLinks && routing }">
                  <RouterLink v-if="logLinks && routing" class="ov-jump" :to="destinationLog(row.key)" :aria-label="`在查询日志里看去向是「${row.label}」的查询`" />
                  <span class="overview-row-name ov-jump-name"><span>{{ row.label }}</span></span>
                  <span class="overview-row-value">{{ formatNumber(row.count) }} · {{ formatPercent(row.share) }}</span>
                  <span class="overview-row-bar" aria-hidden="true"><i :style="{ width: `${row.share * 100}%` }"></i></span>
                </div>
              </div>
              <p v-else class="overview-empty">{{ card.empty }}</p>
              <p v-if="card.rows.length && card.foot" class="overview-card-foot">{{ card.foot }}</p>
            </section>
          </div>
        </div>

        <!-- 智能流控占一整行：开着时左边是这个时段各道防线拦了多少，中间是内存、轮流和卡住的查询，右边是被拦得最多的设备；没开时只有一句什么时候该开、
             去哪里开。内核太旧没有这些指标时不出
             Flow control takes a full row: when on, what each defence refused over the period on the left, memory, turns and stuck queries in the middle, and the
             devices refused most on the right; when off, one line on when to turn it on and where. No card when the kernel is too old to report it -->
        <section v-if="flow" class="ui-card overview-card overview-card--flow" aria-label="智能流控">
          <div class="overview-card-head">
            <h2 class="ui-card__label">智能流控</h2>
            <span class="ui-tag" :class="flowTag.tone ? `ui-tag--${flowTag.tone}` : ''">{{ flowTag.label }}</span>
          </div>
          <div v-if="flow.on" class="overview-flow">
            <div class="overview-flow-block">
              <h3 class="overview-flow-title">为什么拦下</h3>
              <div class="overview-rows">
              <div v-for="row in flow.view.refused" :key="row.key" class="overview-row">
                <span class="overview-row-name"><span>{{ row.label }}</span></span>
                <span class="overview-row-value">{{ formatNumber(row.count) }} 次</span>
              </div>
              <!-- 时段在宽屏上不写：卡片右上角的标签已经写着；手机上照旧写 / The period is left out on wide screens, where the tag at the top right gives it; phones keep it -->
              <p v-if="!flow.view.refused.length" class="overview-empty"><span class="overview-flow-period">{{ flow.view.period }}</span>一次都没拦过，各台设备都照常解析。</p>
              </div>
            </div>
            <div class="overview-flow-block">
              <h3 class="overview-flow-title">运行情况</h3>
              <dl class="overview-flow-state">
                <div><dt class="ui-lbl">内存</dt><dd><b v-if="flow.view.memory" :class="`overview-text--${flow.view.memory.tone === 'ok' ? 'healthy' : flow.view.memory.tone === 'warn' ? 'degraded' : 'unhealthy'}`">{{ flow.view.memory.label }}</b><template v-else>没吃紧</template></dd></div>
                <div><dt class="ui-lbl">按设备轮流</dt><dd>{{ flow.view.turns ? `${formatNumber(flow.view.turns)} 次` : '没有' }}</dd></div>
                <div><dt class="ui-lbl">卡住等上游</dt><dd>{{ flow.view.stuck ? `${formatNumber(flow.view.stuck)} 个` : '没有' }}</dd></div>
              </dl>
            </div>
            <!-- 没有设备被拦时，三块并排的宽屏上这一块也留着、写一句没有，不在右边空出一大片；不并排时（手机、两两并排、一栏到底）就不出，和以前一样
                 With no device refused, this block stays on wide screens where the three stand side by side, with a line saying so, rather than leave the
                 right third blank; where they do not (phones, pairs, one column) it is left out as before -->
            <div class="overview-flow-block" :class="{ 'overview-flow-block--empty': !flow.view.clients.length }">
              <h3 class="overview-flow-title">拦得最多的设备</h3>
              <p v-if="!flow.view.clients.length" class="overview-empty">{{ flow.view.total ? '被拦的查询没有记到哪台设备上。' : '没有设备被拦过。' }}</p>
              <div v-else class="overview-rows">
              <div v-for="client in flow.view.clients" :key="client.client" class="overview-row" :class="{ 'ov-jumps': logLinks }">
                <RouterLink v-if="logLinks" class="ov-jump" :to="rankingLog('clients', client.client)" :aria-label="`在查询日志里看 ${client.client} 的查询`" />
                <span class="overview-row-name ov-jump-name"><span class="ui-mono">{{ client.client }}</span></span>
                <!-- 设备的次数是内核启动以来的（按时段算的话表里来回换人就不准了），时段不是启动以来时写明「累计」 / A device's count runs from the kernel's start (counting it
                     by period would go wrong as the table swaps devices), so it says 累计 when the period is not since the start -->
                <span class="overview-row-value">{{ flow.view.period === '启动以来' ? '' : '累计 ' }}{{ formatNumber(client.refused) }} 次</span>
                <p v-if="client.ago" class="overview-row-sub">最近一次 {{ client.ago }}</p>
              </div>
              </div>
            </div>
          </div>
          <p v-else class="overview-flow-off"><span>路由器这类内存小的设备建议打开：某台设备猛发查询时，只有它收到 SERVFAIL，别的设备照常解析。</span><RouterLink class="ui-btn ui-btn--secondary" :to="FLOW_SETTINGS"><SlidersHorizontal :size="16" aria-hidden="true" />去开启</RouterLink></p>
        </section>

        <!-- 底下一排：响应码分布、缓存构成（有数据才出）和当前运行配置；三张卡同高，运行配置的按钮落在底边
             The bottom row: response codes, cache composition (drawn only with data) and the running configuration; three cards of one height, the configuration's buttons on the bottom edge -->
        <div class="overview-trio">
          <section v-for="card in pairCards" :key="card.key" class="ui-card overview-card overview-card--share" :aria-label="card.title">
            <div class="overview-card-head">
              <h2 class="ui-card__label">{{ card.title }}</h2>
              <span class="overview-card-note"><UiDotText :parts="card.note" /></span>
            </div>
            <div class="overview-rows">
              <div v-for="row in card.rows" :key="row.key" class="overview-row">
                <span class="overview-row-name"><span>{{ row.label }}</span></span>
                <span class="overview-row-value">{{ formatNumber(row.count) }} · {{ formatPercent(row.share) }}</span>
                <span class="overview-row-bar" aria-hidden="true"><i :style="{ width: `${row.share * 100}%` }"></i></span>
              </div>
            </div>
          </section>

          <!-- 运行配置是整体可操作的东西（有自己的按钮和状态），所以是一张卡 / The running configuration is acted on as a whole (its own buttons and state), hence a card -->
          <section class="ui-card overview-card overview-card--config overview-runtime" :aria-label="runtimeState === 'stopped-snapshot' ? '最后运行配置' : '当前运行配置'">
            <div class="overview-card-head">
              <h2 class="ui-card__label">{{ runtimeState === 'stopped-snapshot' ? '最后运行配置' : overview ? '当前运行配置' : '运行配置' }}</h2>
              <span class="ui-tag overview-config-state" :class="configTag.tone ? `ui-tag--${configTag.tone}` : ''">{{ configTag.label }}</span>
            </div>
            <div class="overview-runtime-body">
              <!-- 读者来这里确认的是「现在跑的是哪个版本」：面板的配置版本号做主项（和配置页、历史版本同一个号），其余四项在细线下的摘要条里
                   What the reader checks here is which version is running: the panel's version number leads (the same number as the config page and history), and the other four sit in the strip under the hairline -->
              <template v-if="overview">
                <p class="overview-config-lead"><span>配置版本</span><strong>{{ runningVersion !== null ? `#${runningVersion}` : '面板外的配置' }}</strong></p>
                <p v-if="reloadWords" class="overview-reload-error">{{ reloadWords }}</p>
                <p v-else-if="!overview.active_config.last_reload.success && overview.active_config.last_reload.error" class="overview-reload-error ui-mono">{{ overview.active_config.last_reload.error }}</p>
                <!-- 每一对「名称 值」是一个不拆开的块，点在块之间；哈希照常用等宽 / Each name–value pair is one unbroken block with dots between blocks; hashes stay mono -->
                <p class="overview-config-line ui-dots"><span>已应用 <span class="ui-num">{{ overview.active_config.reload_sequence }}</span> 次</span><span v-if="overview.health.release_version">内核 <span class="ui-num">{{ overview.health.release_version }}</span></span><span v-else>补丁集 <span class="ui-num">{{ overview.health.patchset ? `p${overview.health.patchset}` : '未记录' }}</span></span><span>配置摘要 <span class="ui-mono">{{ shortHash(overview.active_config.sha256, 14) }}</span></span><span>原版提交 <span class="ui-mono">{{ shortHash(overview.health.upstream_commit, 12) }}</span></span></p>
                <dl class="ui-strip overview-config-hashes">
                  <div><dt>已应用</dt><dd><span class="ui-num">{{ overview.active_config.reload_sequence }}</span> 次</dd></div>
                  <!-- fork 发布的内核报日期版本，没有补丁集；旧内核照旧写补丁集 / A fork release reports its date version and has no patchset; older kernels still show the patchset -->
                  <div v-if="overview.health.release_version"><dt>内核</dt><dd class="ui-num">{{ overview.health.release_version }}</dd></div>
                  <div v-else><dt>补丁集</dt><dd class="ui-num">{{ overview.health.patchset ? `p${overview.health.patchset}` : '未记录' }}</dd></div>
                  <div><dt>配置摘要</dt><dd class="ui-mono" :title="overview.active_config.sha256">{{ shortHash(overview.active_config.sha256, 14) }}</dd></div>
                  <div><dt>原版提交</dt><dd class="ui-mono">{{ shortHash(overview.health.upstream_commit, 12) }}</dd></div>
                </dl>
              </template>
              <!-- 没运行过就没有配置可说：一句话代替一排占位 / Never run means no configuration to report: one sentence instead of a row of placeholders -->
              <p v-else class="overview-config-empty">KixDNS 启动后显示正在运行的配置。</p>
            </div>
            <!-- 按钮不能按时只说什么时候能按，状态由页顶提示说；PID 在系统页页头里，这里不重复
                 When the buttons are unavailable this says when they will be, the page notice says why; the PID lives in the system page's header -->
            <div class="overview-runtime-foot">
              <span v-if="runtimeState !== 'live' || !overview || panelDown" class="overview-runtime-note">{{ panelDown ? '连上面板后才能清空缓存' : runtimeState === 'unavailable-snapshot' ? '实时数据恢复后才能清空缓存' : 'KixDNS 运行后才能清空缓存' }}</span>
              <span class="overview-runtime-actions">
                <RouterLink class="ui-btn ui-btn--secondary" to="/config"><SlidersHorizontal :size="16" aria-hidden="true" />管理配置</RouterLink>
                <button class="ui-btn ui-btn--danger" type="button" :disabled="flushing || runtimeControlsDisabled" @click="flushCache"><Eraser :size="16" aria-hidden="true" />{{ flushing ? '正在清空' : '清空缓存' }}</button>
              </span>
            </div>
          </section>
        </div>
      </section>

      <section id="overview-panel-stats" v-show="activeView === 'stats'" class="overview-view" role="tabpanel" aria-labelledby="overview-tab-stats" tabindex="0">
        <!-- 页签已经写了「查询排行」，这里不再重复标题：这一行只说时段和总量，右边是窗口和清空。
             The tab already says 查询排行, so no repeated title: this line gives the period and the volume, with the window and clearing on the right. -->
        <!-- 统计没启用、内核不支持时，时段、总量和窗口都无从说起，整行不出 / With statistics off or unsupported there is no period, volume or window to speak of, so the line is omitted -->
        <!-- 没运行过：没有窗口、没有总量可说，工具行不出；两张表照样留着（首次安装保留完整布局），各写「尚无数据」
             Never run: no window or volume to speak of, so no toolbar; both tables stay (first install keeps the full layout), each reading 尚无数据 -->
        <div v-if="runtimeState !== 'stopped-empty' && showStatsSection && displayStats?.enabled !== false" class="overview-toolbar">
          <p class="ui-dots"><span>{{ statsWindowLabel }}</span><template v-if="displayStats"><span>已观察 {{ formatNumber(displayStats.requests_observed) }} 次请求</span><span v-if="displayStats.dropped_updates">丢弃 {{ formatNumber(displayStats.dropped_updates) }} 次统计更新</span></template></p>
          <div class="overview-toolbar-tools">
            <UiTabs v-model="statsWindowKey" variant="segment" :items="statsWindowItems" label="统计窗口" />
            <!-- 清空按钮一直在，没东西可清、读不到排行时置灰：分段不会因为它出现消失而左右跳
                 The clear button is always there, disabled with nothing to clear or no data read, so the segment never shifts -->
            <button class="ui-btn ui-btn--danger overview-clear" type="button" title="清空查询排行" :disabled="statsClearing || runtimeControlsDisabled || !stats?.enabled || !stats.requests_observed" @click="clearQueryStats" aria-label="清空查询排行"><Eraser :size="16" aria-hidden="true" /><span class="overview-clear__label">清空</span></button>
          </div>
        </div>
        <div v-if="statsError && runtimeState !== 'stopped-empty' && !panelDown" class="ui-notice ui-notice--err overview-notice" role="alert">
          <CircleX :size="16" aria-hidden="true" />
          <span>查询排行读取失败</span>
          <small>{{ statsError }}</small>
          <button class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" type="button" :disabled="statsLoading" @click="loadStats()">重试</button>
        </div>
        <UiEmpty v-if="!showStatsSection" :icon="ChartColumn" title="当前内核不支持查询排行" desc="更新内核后可以按客户端和域名查看请求量。" />
        <div v-else-if="displayStats?.enabled" class="overview-rankings" :class="{ 'is-loading': statsLoading }">
          <section v-for="group in rankingGroups" :key="group.id" class="ui-card overview-card overview-ranking">
            <div class="overview-card-head"><h2 class="ui-card__label">{{ group.title }}</h2><span class="overview-card-note">{{ group.id === 'clients' && displayStats.anonymized_clients ? '按脱敏网段聚合' : group.description }}</span></div>
            <ol v-if="displayStats[group.id].length" class="overview-ranking-list">
              <li v-for="(item, index) in displayStats[group.id]" :key="item.name" :class="{ 'ov-jumps': logLinks }">
                <RouterLink v-if="logLinks" class="ov-jump" :to="rankingLog(group.id, item.name)" :aria-label="`在查询日志里看 ${item.name} 的查询`" />
                <span class="overview-rank">{{ index + 1 }}</span>
                <strong class="ov-jump-name"><template v-for="(part, partIndex) in rankedParts(group.id, item.name)" :key="partIndex"><wbr v-if="partIndex" />{{ part }}</template></strong><span class="overview-rank-count">{{ formatNumber(item.count) }}</span>
                <i aria-hidden="true"><span :style="{ width: `${item.count / (group.id === 'clients' ? maxClient : maxDomain) * 100}%` }"></span></i>
              </li>
            </ol>
            <p v-else class="overview-empty">{{ runtimeState === 'stopped-empty' ? '尚无数据' : group.empty }}</p>
          </section>
        </div>
        <!-- 旧内核要在配置里打开排行；面板不再给这个开关，新内核一直统计，所以出路是更新内核
             Older kernels need rankings switched on in the config; the panel no longer offers that switch and newer kernels always rank, so the way out is a kernel update -->
        <UiEmpty v-else-if="stats" :icon="ChartColumn" title="查询排行没有打开" desc="更新内核后会一直统计，这里按客户端和域名列出请求量。" />
        <p v-else-if="!statsError" class="overview-empty">{{ statsLoading ? '正在读取查询排行' : '查询排行暂不可用' }}</p>
      </section>

      <section id="overview-panel-rules" v-show="activeView === 'rules'" class="overview-view" role="tabpanel" aria-labelledby="overview-tab-rules" tabindex="0">
        <!-- 页签已经叫「规则命中」，表头也写了「命中次数」：卡片不再加标题，只在上面一行说时段，和查询排行同一种排法
             The tab already reads 规则命中 and the column says 命中次数: the card takes no title, the line above gives the period, as in 查询排行 -->
        <div v-if="hitRows.length" class="overview-toolbar"><p>启动以来</p></div>
        <section v-if="hitRows.length" class="ui-card overview-card overview-rules-card" aria-label="每条规则的命中次数">
        <div class="overview-rules">
          <div class="ui-rec-head"><span>阶段</span><span>规则</span><span>规则组</span><span>命中次数</span></div>
          <div v-for="rule in hitRows" :key="`${rule.pipeline}:${rule.phase}:${rule.rule}`" class="ui-rec overview-rule" :class="{ 'ov-jumps': logLinks }">
            <RouterLink v-if="logLinks" class="ov-jump" :to="ruleLog(rule)" :aria-label="`在查询日志里看命中「${hitName(rule.rule, rule.pipeline) ?? rule.rule}」的查询`" />
            <span class="overview-rule-phase"><span class="ui-tag" :class="{ 'overview-phase--request': rule.phase === 'request' }">{{ rule.phase === 'request' ? '请求' : '回答后' }}</span></span>
            <strong class="overview-rule-name ov-jump-name">{{ hitName(rule.rule, rule.pipeline) ?? rule.rule }}</strong>
            <span class="overview-rule-pipeline">{{ pipelineName(rule.pipeline) ?? rule.pipeline }}</span>
            <span class="overview-rule-count">{{ formatNumber(rule.count) }}</span>
            <p class="ui-rec__phone overview-rule-line"><span class="ui-tag" :class="{ 'overview-phase--request': rule.phase === 'request' }">{{ rule.phase === 'request' ? '请求' : '回答后' }}</span><span>{{ pipelineName(rule.pipeline) ?? rule.pipeline }}</span></p>
          </div>
        </div>
        </section>
        <UiEmpty v-else :icon="ListChecks" title="还没有规则命中过" desc="规则命中后，这里按命中次数列出每条规则。" />
      </section>
    </div>
  </div>
</template>

<style scoped>
/* 这一页自己的几个尺寸：卡片之间 20（Surge 的卡片节奏，token 里没有 20 这一档）、卡片内边 24/16（全站卡片的既定内边）、柱图最矮多高、曲线多高、小计数字多大
   This page's own few sizes: 20 between cards (Surge's card rhythm; the scale has no 20 step), 24/16 inside them (the panel's settled card inset), the chart's minimum height, the curve's height, the sub-figure size */
.overview-page { --ov-gap: 20px; --ov-pad: var(--s-5); --ov-pad-top: var(--s-4); --ov-plot: 140px; --ov-spark: 56px; --ov-sub: 20px; display: grid; gap: var(--s-5); color: var(--l-ink); }
/* 骨架块的高度是结果实测的（1440：查询量卡、柱图卡、上游卡、分布卡；375 见文件末尾），只在这里写一次 / Skeleton block heights are measured from the result (1440: volume, bars, upstreams, distribution; 375 at the end of this file), written once here */
.overview-page { --ov-sk-stat: 233px; --ov-sk-bars: 235px; --ov-sk-list: 265px; --ov-sk-list-2: 203px; }
.overview-page > * { min-width: 0; }
.overview-skeleton-meta { width: 16rem; }
.overview-tabs { margin-bottom: 0; }
.overview-view { display: grid; gap: var(--ov-gap); outline-offset: var(--s-1); }
/* 鼠标点进面板不画框，键盘进来照常显示焦点 / No ring when a panel is clicked; keyboard focus still shows */
.overview-view:focus:not(:focus-visible) { outline: none; }

/* ---------- 页头事实行 ---------- */
/* 页头说明本身已经离标题 8，事实行再加 4 就是 12 / The header's meta sits 8 under the title; the facts row adds 4 for 12 */
.overview-facts { flex: 1 1 100%; margin-top: var(--s-1); }
.overview-facts b > .ui-dot { margin-right: calc(var(--s-1) - var(--s-2)); }
.overview-facts b > small { color: var(--l-ink-3); font-weight: var(--w-normal); }

/* ---------- 版式：12 栏。上排左 8 栏两张图卡、右 4 栏两张列表卡，底下一排三张各 4 栏 ----------
   右栏正好是底排一张卡的宽（(100% − 两个卡距) ÷ 3），上下两排的列线因此对齐。两栏各自把第二张卡撑到栏底：左边长高的是柱图，右边是请求分布，两栏底边永远齐平。
   ---------- Layout: 12 columns. Top row: two chart cards over 8 columns, two list cards over 4; below, three cards of 4 each ----------
   The right column is exactly one bottom card wide ((100% − two gaps) ÷ 3), so the rows share column lines. Each column stretches its second card to the
   column's bottom: the bar chart on the left, request distribution on the right, so the two bottoms always meet. */
.overview-grid { display: grid; grid-template-columns: minmax(0, 1fr) calc((100% - 2 * var(--ov-gap)) / 3); gap: var(--ov-gap); align-items: stretch; }
.overview-col { display: grid; grid-template-rows: auto minmax(0, 1fr); gap: var(--ov-gap); min-width: 0; }
/* 右栏的富余给上游状态：请求分布按内容高、底边内距和别的卡一样，上游那几行在卡里均匀铺开（以前延迟细条撑着它，去掉以后富余落到了请求分布底下）
   The right column's slack goes to upstream status: request distribution takes its content height with the usual bottom inset, and the upstream rows spread
   evenly in their card (the latency bars used to fill it; without them the slack fell under request distribution) */
.overview-col--side { grid-template-rows: minmax(0, 1fr) auto; }
.overview-col--side > .overview-card--upstreams { display: flex; flex-direction: column; }
.overview-col--side > .overview-card--upstreams > .overview-rows { flex: 1 1 auto; align-content: space-evenly; }
/* 没运行过时卡里只有一句「尚无数据」：左栏按内容高；右栏两张卡平分富余、一样高，底边和左栏齐平，不在右下留一块空（两栏并排时，1160 起） / Never run, each card holds one line of 尚无数据: the left column takes its content height; the right column's two cards share the slack equally, so they match in height and end level with the left, leaving no hole at the bottom right (only while the two columns stand side by side, from 1160) */
.overview-grid.is-empty .overview-col { grid-template-rows: none; align-content: start; }
@media (min-width: 1160px) { .overview-grid.is-empty > .overview-col--side { grid-template-rows: auto auto; align-content: stretch; } }
.overview-trio { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: var(--ov-gap); }
/* 智能流控：三块并排，和底下三张卡的内容对齐：列间距是卡片间距加上两侧的内边距，每块就和底下一张卡的内容一样宽、起点一样；窄了叠起来。
   三块并排时每块顶上有一行小标题（第三块没有设备时也留着，见模板）；不并排时没有标题，样子和以前一样
   Flow control: three blocks side by side, aligned with the content of the three cards below: the column gap is the card gap plus the padding on
   both sides, so each block is as wide as a card's content and starts where it does; stacked when narrow. Side by side, each block has a small
   heading (the third stays even without devices, see the template); otherwise there are no headings and it looks as before */
.overview-flow { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: var(--ov-gap) calc(var(--ov-gap) + 2 * var(--ov-pad)); align-items: start; }
.overview-flow-block { min-width: 0; }
.overview-flow-title { display: none; margin: 0; color: var(--l-ink-3); font-size: var(--t-2); font-weight: var(--w-normal); line-height: var(--lh-base); }
.overview-flow-state { display: grid; gap: 8px; margin: 0; }
.overview-flow-state > div { display: flex; justify-content: space-between; gap: 12px; }
.overview-flow-state dd { margin: 0; text-align: right; }
/* 电脑宽屏（三块并排）：每块顶上一行小标题，中间那块和两边一样是一行行的名字和值（照 .overview-row 的样子），三块的行对得齐；手机和窄屏照旧
   Wide desktop screens (three abreast): a small heading over each block, and the middle block in rows of name and value like the other two (styled as
   .overview-row) so the three blocks' rows line up; phones and narrower screens keep the old look */
@media (min-width: 1200px) {
  .overview-flow { margin-top: var(--s-3); }
  .overview-flow-title { display: block; }
  .overview-flow-period { display: none; }
  .overview-flow-state { gap: 0; margin-top: var(--s-1); }
  .overview-flow-state > div { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--s-1) var(--s-3); align-items: center; padding: var(--s-3) 0; border-top: 1px solid var(--l-hair); font-size: var(--t-3); }
  .overview-flow-state > div:first-child { padding-top: var(--s-2); border-top: 0; }
  .overview-flow-state > div:last-child { padding-bottom: 0; }
  .overview-flow-state dt { display: flex; align-items: center; gap: var(--s-2); min-width: 0; color: var(--l-ink); font-size: inherit; font-weight: var(--w-medium); letter-spacing: normal; text-transform: none; }
  .overview-flow-state dd { color: var(--l-ink-2); font-variant-numeric: tabular-nums; white-space: nowrap; }
}
.overview-flow-off { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 12px; margin: 0; }
.overview-trio > :only-child { grid-column: 1 / -1; }

/* ---------- 卡片：小标签、右上角一句灰字、内容 ---------- */
/* 标题行离卡顶 16（手机 12），和组件库卡片头一样；两侧和底边是 24/16 / The title row sits 16 (12 on phones) under the card's top edge, as the kit's card head does; sides and bottom are 24/16 */
/* 组件库让卡片里的 div 伸展；这里只有柱图那块该伸展 / The kit lets a card's divs grow; here only the chart block should */
.overview-card { position: relative; padding: var(--ov-pad-top) var(--ov-pad) var(--ov-pad); }
.overview-card > div, .overview-card > dl, .overview-card > p { flex: 0 0 auto; }
/* 标题不让：右边的说明放不下时整句换到标题下面一行（手机上前一天的快照「截至 MM/DD HH:MM 的…」），不再把「查询量 · 启动以来」挤成几行、
   折掉中间的点 / The title never gives way: a note that does not fit moves whole to the line under it (a snapshot from the day
   before on a phone, 「截至 MM/DD HH:MM 的…」), instead of squeezing 查询量 · 启动以来 onto several lines and folding away its dot */
.overview-card-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--s-1) var(--s-3); }
.overview-card-head h2 { min-width: 0; }
.overview-card-note { color: var(--l-ink-3); font-size: var(--t-2); font-variant-numeric: tabular-nums; white-space: nowrap; }
.overview-card-note b { color: var(--l-ink-2); font-weight: var(--w-medium); }
.overview-empty { margin: 0; padding: var(--s-3) 0 0; color: var(--l-ink-3); font-size: var(--t-2); }
/* 请求分布底下的说明：哪些请求的去向数不准 / The note under the request distribution: which requests' destinations cannot be counted exactly */
.overview-card-foot { margin: var(--s-3) 0 0; color: var(--l-ink-3); font-size: var(--t-1); line-height: var(--lh-base); }

/* ---------- 查询量卡 ---------- */
/* 曲线要贴到卡片的三条边，卡片不留下内边距，溢出裁掉 / The curve must reach three of the card's edges, so the card keeps no bottom padding and clips overflow */
.overview-card--volume { overflow: hidden; padding-bottom: 0; }
.overview-total { display: flex; align-items: baseline; gap: var(--s-2); margin: var(--s-2) 0 0; }
/* 不在数字中间断行：十位数完整写出；字形自带的左边空白按字号收回，第一笔和标签对齐
   Never break inside a number: ten digits are written in full; the glyph's own left bearing is taken back so the first stroke lines up with the label */
.overview-total-value { margin-left: -0.04em; font-family: var(--f-display); font-size: var(--t-7); font-weight: var(--w-heavy); font-variant-numeric: tabular-nums; letter-spacing: -.02em; line-height: var(--lh-tight); white-space: nowrap; }
.overview-total small { color: var(--l-ink-2); font-size: var(--t-3); font-weight: var(--w-bold); }
/* 三项小计共用两行：名称一行、数一行，名称折行时三个数仍在一条线上 / Three sub-figures on two shared rows, names then figures, so the figures stay level when a name wraps */
.overview-subs { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); grid-template-rows: auto auto; margin: var(--s-4) 0 0; padding: var(--s-3) 0 var(--s-4); border-top: 1px solid var(--l-hair); }
.overview-subs > div { grid-row: span 2; display: grid; grid-template-rows: subgrid; row-gap: var(--s-1); min-width: 0; padding-left: var(--s-4); border-left: 1px solid var(--l-hair); }
.overview-subs > div:first-child { padding-left: 0; border-left: 0; }
.overview-subs dt { grid-row: 1; margin: 0; }
.overview-subs dd { grid-row: 2; display: flex; align-items: baseline; gap: var(--s-1); margin: 0; font-family: var(--f-display); font-size: var(--ov-sub); font-weight: var(--w-heavy); font-variant-numeric: tabular-nums; letter-spacing: -.01em; line-height: var(--lh-tight); white-space: nowrap; }
.overview-subs dd small { color: var(--l-ink-2); font-size: var(--t-3); font-weight: var(--w-medium); letter-spacing: 0; }
.overview-spark-box { margin: 0 calc(var(--ov-pad) * -1); }
/* 趋势线和柱图同色：它们说的是同一件事 / The curve and the bars share one colour: they say the same thing */
.overview-spark { display: block; width: 100%; height: var(--ov-spark); color: var(--accent); overflow: visible; }
.overview-spark-area { fill: url(#overview-spark-fill); stroke: none; }
.overview-spark-line { fill: none; stroke: var(--accent); stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; vector-effect: non-scaling-stroke; }
.overview-spark-line--live { stroke-dasharray: 3 3; }
.overview-spark-pending { margin: 0; padding-top: var(--s-3); color: var(--l-ink-3); font-size: var(--t-2); line-height: var(--lh-base); }
.overview-card--volume .overview-spark-pending { padding-bottom: var(--ov-pad); }

/* ---------- 每小时查询卡 ---------- */
/* 刻度值放在右边 44 的空档里，不压在柱子上：最高的几根柱子常常就在右端（傍晚） / Gridline values sit in a 44 gutter on the right, never over a bar: the tallest bars are often at the right end (the evening) */
.overview-card--bars > .overview-bars { --ov-gutter: 44px; flex: 1 1 auto; display: flex; flex-direction: column; min-height: 0; margin-top: var(--s-3); }
.overview-bars-plot { position: relative; flex: 1 1 auto; min-height: var(--ov-plot); border-bottom: 1px solid var(--l-line-strong); }
.overview-bars-cols { position: absolute; top: 0; right: var(--ov-gutter); bottom: 0; left: 0; display: flex; align-items: flex-end; gap: var(--s-2); padding: 0 var(--s-1); }
/* 没请求的小时也留 2 高：看得出那一小时有采样，只是没人问 / An hour with no requests still draws 2 tall: it was sampled, nobody asked */
.overview-bars-cols > i { flex: 1 1 0; min-width: 0; min-height: calc(var(--s-1) / 2); border-radius: var(--r-1); background: var(--accent); }
.overview-bars-cols > i.is-live { opacity: .35; }
/* 网格线穿过空档到卡边，刻度值骑在线上、靠右，底色盖住身后那段虚线 / Gridlines run through the gutter to the card edge; the value rides the line at the right, its fill covering the dashes behind it */
.overview-bars-line { position: absolute; right: 0; left: 0; border-top: 1px dashed var(--l-line-strong); }
.overview-bars-line > i { position: absolute; top: 50%; right: 0; padding-left: var(--s-1); background: var(--l-surface); color: var(--l-ink-3); font-size: var(--t-1); font-style: normal; font-variant-numeric: tabular-nums; line-height: 1; white-space: nowrap; transform: translateY(-50%); }
.overview-bars-axis { position: relative; height: calc(var(--t-1) * var(--lh-base)); margin: var(--s-2) var(--ov-gutter) 0 0; color: var(--l-ink-3); font-size: var(--t-1); font-variant-numeric: tabular-nums; }
.overview-bars-axis > span { position: absolute; top: 0; transform: translateX(-50%); white-space: nowrap; }
.overview-bars-axis > span.is-start { transform: none; }
.overview-bars-axis > span.is-end { transform: translateX(-100%); }

@media (min-width: 641px) { .overview-notice--phone { display: none; } }
/* 手机上这一行是一句灰字，不是一个填色的框：少占首屏 / On phones this line is grey text, not a filled box: less of the first screen */
.ui-notice.overview-notice--phone { padding: 0; background: transparent; color: var(--l-ink-2); font-size: var(--t-2); }
/* ---------- 列表卡：一行一个名字、右对齐的数、一条细条 ---------- */
.overview-card--upstreams.is-refreshing .overview-rows { opacity: .72; transition: opacity var(--m-quick) var(--ease-spring); }
.overview-rows { display: grid; margin-top: var(--s-1); }
/* 点进查询日志：盖在行上的链接，行本身不动；悬停时名字带下划线，键盘焦点照常画框（往外让 4，不压住字）
   Into the query log: a link laid over the row, the row itself untouched; on hover the name is underlined, and keyboard focus draws the usual ring (4 outside, clear of the text) */
.ov-jumps { position: relative; }
.ov-jump { position: absolute; inset: calc(var(--s-1) * -1); z-index: 1; border-radius: var(--r-1); }
.ov-jump:focus-visible { outline: 2px solid var(--focus); outline-offset: 0; }
/* 上游地址的末段在 inline-flex 里，下划线传不进去，单独给末段的地址 / The address tail sits in an inline-flex the underline does not reach, so the address's last part takes it itself */
@media (hover: hover) { .ov-jumps:has(> .ov-jump:hover) :is(.ov-jump-name, .ov-jump-name .overview-address-tail > .overview-address-end) { text-decoration: underline; text-decoration-color: var(--l-edge-hover); text-underline-offset: 3px; } }
.overview-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--s-1) var(--s-3); align-items: center; padding: var(--s-3) 0; border-top: 1px solid var(--l-hair); font-size: var(--t-3); }
.overview-row:first-child { padding-top: var(--s-2); border-top: 0; }
.overview-row:last-child { padding-bottom: 0; }
.overview-row-name { display: flex; align-items: center; gap: var(--s-2); min-width: 0; font-weight: var(--w-medium); }
.overview-row-tag { color: var(--l-ink-3); font-size: var(--t-2); font-weight: var(--w-normal); }
.overview-row-value { color: var(--l-ink-2); font-variant-numeric: tabular-nums; text-align: right; white-space: nowrap; }
.overview-row-bar { grid-column: 1 / -1; height: var(--s-1); overflow: hidden; border-radius: var(--r-full); background: var(--l-hair); }
/* 很小的一段也画 4 宽，不会成一个点 / A tiny share still draws 4 wide instead of a speck */
.overview-row-bar > i { display: block; height: 100%; min-width: var(--s-1); border-radius: inherit; background: var(--accent); }
.overview-row-sub { grid-column: 1 / -1; margin: 0; color: var(--l-ink-3); font-size: var(--t-2); font-variant-numeric: tabular-nums; }
.overview-row-sub b { color: var(--l-ink-2); font-weight: var(--w-medium); }
.overview-text--degraded, .overview-row-sub b.overview-text--degraded { color: var(--warn-l); }
.overview-text--unhealthy, .overview-row-sub b.overview-text--unhealthy { color: var(--err-l); }
.overview-address { min-width: 0; overflow-wrap: anywhere; }
.overview-address-tail { display: inline-flex; flex-wrap: wrap; align-items: baseline; gap: 2px var(--s-2); max-width: 100%; vertical-align: top; }
.overview-dot { flex: 0 0 auto; }
.overview-dot--healthy { background: var(--ok-mark-l); }
.overview-dot--degraded { background: var(--warn-l); }
.overview-dot--unhealthy { background: var(--err-l); }
.overview-dot--pending { background: var(--l-ink-3); }

/* ---------- 查询排行、规则命中：页签下一行说明，右边工具 ---------- */
.overview-toolbar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--s-2) var(--s-4); min-height: var(--h-md); }
.overview-toolbar p, .overview-config-meta, .overview-runtime-note { margin: 0; color: var(--l-ink-3); font-size: var(--t-2); font-variant-numeric: tabular-nums; }
.overview-toolbar-tools { display: flex; align-items: center; gap: var(--s-2); }
/* 清空和「清空缓存」「停止」一样是带红边的按钮，盒子贴着版心右边 / 清空 is an outlined destructive button like 清空缓存 and 停止, its box on the measure's right edge */
.overview-clear { flex: none; }
/* 手机上只留橡皮擦图标的 36 方块，不像第四个筛选项；名字在 aria-label 和 title 里 / On phones only a 36 square with the eraser icon remains, so it no longer reads as a fourth filter; its name lives in aria-label and title */
@media (max-width: 640px) { .overview-clear { width: var(--h-md); padding: 0; } .overview-clear__label { display: none; } }
.overview-rankings { position: relative; display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--ov-gap); transition: opacity var(--m-quick) var(--ease-spring); }
.overview-rankings.is-loading { opacity: .5; }
/* 两张排行各是一张卡，卡与卡之间是卡距，不再画竖线隔开；最后一行不再自带下边距，卡底只留卡片内边距
   Each ranking is a card with the card gap between them, no vertical hairline; the last row drops its own bottom padding so only the card's padding remains */
.overview-ranking { min-width: 0; }
.overview-ranking .overview-ranking-list { margin-top: var(--s-2); }
.overview-ranking-list li:last-child { padding-bottom: 0; }
.overview-ranking-list { margin: 0; padding: 0; list-style: none; }
/* 每行只有一条横线：细条本身。行与行之间不再加分隔线 / Each row draws one horizontal line, its bar; no divider between rows */
.overview-ranking-list li { display: grid; grid-template-columns: var(--s-5) minmax(0, 1fr) auto; gap: var(--s-2); align-items: baseline; padding: var(--s-2) 0 var(--s-3); line-height: calc(var(--s-5) - 2px); }
/* 名次和规则列表的序号一样：正文字体、等宽数字、不补零 / Ranks read like rule numbers: body face, tabular figures, no zero padding */
.overview-rank { color: var(--l-ink-3); font-size: var(--t-1); font-variant-numeric: tabular-nums; }
.overview-ranking-list strong { min-width: 0; font-size: var(--t-2); font-weight: var(--w-medium); overflow-wrap: anywhere; }
.overview-rank-count { font-size: var(--t-2); font-variant-numeric: tabular-nums; }
.overview-ranking-list li > i { grid-column: 2 / -1; height: var(--s-1); overflow: hidden; border-radius: var(--r-full); background: var(--l-sunk); }
.overview-ranking-list i > span { display: block; height: 100%; border-radius: inherit; background: var(--l-ink); }
/* 排行的条是数字的陪衬：中灰、3 高，紧贴在名字下面；墨色只留给数字。行距收紧，一屏多放几条
   Ranking bars accompany the numbers: mid grey, 3 tall, tucked under the name; ink stays with the figures. Tighter rows show more per screen */
.overview-ranking-list li { row-gap: var(--s-1); padding: var(--s-2) 0; }
.overview-ranking-list li > i { height: var(--s-1); }
/* 商业版：排行的条用品牌色，和概览别的条一致 / Commercial pass: ranking bars take the accent, like every other bar on the overview */
.overview-ranking-list i > span { background: var(--accent); }

/* 表头和各行共用一套列宽：规则名那一列按内容定宽，Pipeline 紧跟在后面，次数靠右。
   组件库把首列以外的表头都右对齐，这里只有次数是数字列，规则和 Pipeline 的表头改回左对齐。
   Head and rows share one set of columns: the rule column fits its content, Pipeline follows right after, the count sits right.
   The kit right-aligns every heading after the first; here only the count is numeric, so the rule and Pipeline headings align left. */
/* 规则、Pipeline 两列平分剩下的宽度，Pipeline 从中线开始：宽屏上规则名和次数之间有一列垫着，不是一整段空白
   Rule and pipeline split the spare width, so the pipeline starts at the middle: on a wide screen a column bridges the rule and
   its count instead of one long gap */
.overview-rules { display: grid; grid-template-columns: auto minmax(0, 1fr) minmax(0, 1fr) auto; column-gap: var(--s-6); }
.overview-rules .ui-rec, .overview-rules .ui-rec-head { grid-column: 1 / -1; grid-template-columns: subgrid; column-gap: inherit; }
.overview-rules .ui-rec-head > :nth-child(2), .overview-rules .ui-rec-head > :nth-child(3) { text-align: left; }
.overview-rule { align-items: baseline; }
/* 卡里的表：表头就是卡的第一行，最后一行不画底线、不留下边距 / The table in its card: the column names are the card's first line; the last row has no bottom rule or padding */
.overview-rules-card .ui-rec:last-child { min-height: 0; padding-bottom: 0; border-bottom: 0; }
/* 手机上没有表头：第一行不留上边距，卡片上沿和别的卡一样 / Phones have no column head: the first row keeps no top padding, so the card's top inset matches the others */
/* 第一行紧跟在（窄屏藏起来的）表头后面：`:first-of-type` 匹配不到它，按「表头后面那一行」找 / The first row follows the (hidden on narrow screens) column head: `:first-of-type` never matched it, so it is found as the row after the head */
@media (max-width: 899px) { .overview-rules-card .ui-rec-head + .ui-rec { padding-top: 0; } }
/* 手机上工具行只有一行字时不撑到 36：说明和卡片之间不再空出一截 / On phones a one-line toolbar is not stretched to 36, so no gap opens between the caption and the card */
@media (max-width: 640px) { .overview-toolbar { min-height: 0; } }
.overview-rule-name { min-width: 0; font-size: var(--t-3); font-weight: var(--w-medium); overflow-wrap: anywhere; }
.overview-rule-pipeline { min-width: 0; color: var(--l-ink-3); font-size: var(--t-2); overflow-wrap: anywhere; }
.overview-rule-count { text-align: right; font-variant-numeric: tabular-nums; }
/* 「请求」阶段标签用已发布的绿，保留。 / The 请求 phase tag keeps its released green. */
.overview-phase--request { color: var(--ok-l); border-color: var(--ok-line-l); }
.overview-rule-line { align-items: center; gap: var(--s-2); margin: 0; color: var(--l-ink-3); font-size: var(--t-2); }

/* ---------- 当前运行配置卡：主项、细线下的摘要条、底边的按钮 ---------- */
.overview-runtime-body { display: grid; gap: var(--s-3); margin-top: var(--s-2); }
/* 卡片被撑高时按钮仍落在底边 / When the card is stretched the buttons stay on the bottom edge */
.overview-runtime-foot { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-2) var(--s-4); margin-top: auto; padding-top: var(--s-4); color: var(--l-ink-3); font-size: var(--t-2); }
.overview-config-empty { margin: 0; color: var(--l-ink-3); font-size: var(--t-2); }
.overview-config-lead { display: grid; gap: var(--s-1); margin: 0; }
.overview-config-lead > span { color: var(--l-ink-3); font-size: var(--t-1); }
.overview-config-lead > strong { color: var(--l-ink); font-family: var(--f-display); font-size: var(--t-6); font-weight: var(--w-heavy); letter-spacing: -.02em; line-height: var(--lh-tight); }
.overview-reload-error { margin: var(--s-1) 0 0; color: var(--warn-l); font-size: var(--t-2); overflow-wrap: anywhere; }
.overview-config-line { display: none; margin: 0; color: var(--l-ink-2); font-size: var(--t-2); }
.overview-config-hashes { padding-top: var(--s-3); border-top: 1px solid var(--l-hair); }
/* 卡片只剩 270 宽时（1200–1350 的预览版式）摘要条照样两列：最宽的散列 112，放得下；按自动列它会掉成一列、把这一排撑高
   With the card down to 270 (the preview layout at 1200–1350) the strip keeps two columns: the widest hash is 112 and fits; auto columns dropped it to one and stretched the row */
@media (min-width: 641px) { .overview-config-hashes { grid-template-columns: repeat(auto-fit, minmax(112px, 1fr)); column-gap: var(--s-4); } }
.overview-runtime-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-2); margin-left: auto; }

/* ---------- 骨架：按结果实测的尺寸画，间距同结果 ---------- */
.overview-skeleton { display: grid; grid-template-columns: minmax(0, 1fr) calc((100% - 2 * var(--ov-gap)) / 3); gap: var(--ov-gap); }
.overview-skeleton-col { display: grid; gap: var(--ov-gap); align-content: start; }
.overview-skeleton-col > i { border-radius: var(--r-3); }
.overview-skeleton-stat { height: var(--ov-sk-stat); }
.overview-skeleton-bars { height: var(--ov-sk-bars); }
.overview-skeleton-list { height: var(--ov-sk-list); }
.overview-skeleton-list + .overview-skeleton-list { height: var(--ov-sk-list-2); }
.overview-sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }

/* 1160–1199：右栏收到 360，底下一排两张、第三张（单数时的最后一张）满宽。再窄左栏就不到 480（侧栏 232 + 页边 64 + 右栏 380），
   三项小计会折行，所以 1159 起一栏到底 / 1160–1199: the right column narrows to 360; the bottom row holds two, an odd last card spans the row.
   Narrower, the left column drops under 480 (sidebar 232 + page gutters 64 + right column 380) and the sub-figures wrap, so from 1159 it is one column */
/* 1200–1279：三分之一窄到 288–315，上游地址会折行；右栏先停在 360，上下两排的列线只在 1280 以上对齐
   1200–1279: a third shrinks to 288–315 and upstream addresses wrap; the right column holds at 360, and the rows share column lines only from 1280 */
@media (max-width: 1279px) {
  .overview-grid, .overview-skeleton { grid-template-columns: minmax(0, 1fr) 360px; }
}
/* 智能流控的三块跟着底下三张卡排：卡片两两并排时它也两块并排、第三块占一整行，一栏到底时它也叠起来，各块始终和卡片的内容对齐
   Flow control's three blocks follow the three cards below: paired when the cards pair, the third then taking a full row, and stacked when the cards
   stack, so each block stays aligned with a card's content */
@media (max-width: 1199px) {
  .overview-trio, .overview-flow { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .overview-flow-block--empty { display: none; }
  .overview-trio > :last-child:nth-child(odd), .overview-flow > :last-child:nth-child(odd) { grid-column: 1 / -1; }
}
@media (max-width: 1159px) {
  .overview-grid, .overview-col, .overview-trio, .overview-flow, .overview-skeleton, .overview-skeleton-col { grid-template-columns: minmax(0, 1fr); grid-template-rows: none; }
  .overview-trio > :last-child:nth-child(odd), .overview-flow > :last-child:nth-child(odd) { grid-column: auto; }
}
/* 768–860 和 960–1159：两张图卡照旧占满一行，下面的卡两两并排（上游状态挨着请求分布，响应码挨着缓存构成，运行配置占一整行），
   不再一张张拉满整行，让右端的数字离名字很远；每对卡等高。861–959 有侧栏，并排的卡不到 320，上游地址会折行，照旧一张一行
   768–860 and 960–1159: the two chart cards still take full rows, and the cards below pair up (upstream status beside request distribution, response codes
   beside cache composition, the running config on a full row) instead of each stretching across the row and stranding its right-hand figures; each pair is one
   height. At 861–959 the sidebar leaves paired cards under 320, where upstream addresses wrap, so the cards stay one per row */
@media (min-width: 768px) and (max-width: 860px), (min-width: 960px) and (max-width: 1159px) {
  .overview-col--side, .overview-trio, .overview-flow, .overview-skeleton-col + .overview-skeleton-col { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .overview-trio > :last-child:nth-child(odd), .overview-flow > :last-child:nth-child(odd) { grid-column: 1 / -1; }
  /* 并排的两块骨架一样高，和读出来以后并排的两张卡一样（实测 247） / The paired skeleton blocks share one height, like the paired cards once loaded (measured 247) */
  .overview-page { --ov-sk-list: 247px; --ov-sk-list-2: 247px; }
}
/* 861–959 一栏到底时上游状态也是 247 高（地址折行前那一档）：第一块骨架跟着，读出来时下面不跳 / At 861–959, one card per row, 上游状态 is 247 too: the first skeleton block follows so nothing below jumps on load */
@media (min-width: 861px) and (max-width: 959px) { .overview-page { --ov-sk-list: 247px; } }
/* 900 以下：一栏到底，卡片按原来的顺序叠；规则换成两行式（四列挤不下）
   Below 900: a single column, the cards stacked in the same order; rules turn to two-line rows (four columns no longer fit) */
@media (max-width: 899px) {
  .overview-rules { grid-template-columns: minmax(0, 1fr) auto; column-gap: var(--s-4); }
  .overview-rules .ui-rec-head, .overview-rule-phase, .overview-rule-pipeline { display: none; }
  .overview-rules .ui-rec__phone { display: flex; grid-column: 1 / -1; }
  .overview-rule { row-gap: var(--s-1); }
}

@media (max-width: 640px) {
  /* 手机上卡片内边距 16、卡与卡之间 16；柱图不用撑高，最矮 160 / On phones 16 inside and between cards; the chart need not stretch and is at least 160 tall */
  .overview-page { --ov-gap: var(--s-4); --ov-pad: var(--s-4); --ov-pad-top: var(--s-3); --ov-plot: 160px; gap: var(--s-4); }
  .overview-page { --ov-sk-stat: 250px; --ov-sk-bars: 246px; --ov-sk-list: 267px; --ov-sk-list-2: 197px; }
  /* 24 根柱子挤在 311 宽里：缝 3，柱子还有 10 宽 / 24 bars in 311: gaps of 3 leave bars 10 wide */
  .overview-bars-cols { gap: 3px; padding: 0; }
  /* 手机上代次做主项，其余四项收成一行小字 / On a phone the generation leads and the other four fold into one line of small text */
  .overview-config-hashes { display: none; }
  .overview-config-line { display: flex; }
  .overview-toolbar { align-items: stretch; }
  .overview-toolbar-tools { width: 100%; justify-content: space-between; }
  .overview-rankings { grid-template-columns: minmax(0, 1fr); }
  /* 卡片吃掉 32 的宽度：名次只有一位数，列收到 16，域名少折一次 / The card takes 32 of the width: ranks are one digit, so their column narrows to 16 and domains fold less */
  .overview-ranking-list li { grid-template-columns: var(--s-4) minmax(0, 1fr) auto; column-gap: var(--s-1); }
  .overview-toolbar-tools > .ui-seg { flex: 1; }
  .overview-runtime-actions { width: 100%; }
  .overview-runtime-actions > * { flex: 1 1 0; }
}
</style>
