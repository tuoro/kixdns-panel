<script setup lang="ts">
import { Check, ChevronDown, ChevronRight, CircleX, LoaderCircle, Network, Power, TriangleAlert, X } from '@lucide/vue'
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { CONFIG_WRITTEN_EVENT, apiRequest, isPanelDown, jsonBody } from '../api/client'
import type { ConfigDocument, ConfigVersion, ConfigVersions, DnsDiagnostic, IpRegion, KixdnsKernel, Overview, ServiceStatus } from '../api/types'
import { runningVersionId } from '../running-version'
import UiDotText from '../components/ui/UiDotText.vue'
import UiEmpty from '../components/ui/UiEmpty.vue'
import UiPageHeader from '../components/ui/UiPageHeader.vue'
import UiSelect from '../components/ui/UiSelect.vue'
import { useConnection } from '../composables/useConnection'
import { backUnconfirmed, downShownHere, noteRead, readBeforeTelling, useServiceStart } from '../composables/useServiceStart'
import { serviceTone } from '../service-state'
import { readConfig } from '../config-model/document'
import { isIp } from '../config-model/model'
import { traceNames, type TraceNames } from '../config-model/trace-names'
import { answeredByUpstream, asksUpstream, describeStep, forwardStates, detailValue, noteRuns, formatElapsed, forwardTarget, groupTrace, hidePlumbing, isDnsSuccess, missedRulesText, parseDnsAnswer, responseCodeName, ruleName, traceIdle, traceTone, type TextPart } from '../diagnostics'
import { clientRegionText, knownRegions, lookupRegions, regionText } from '../ip-region'
import { vLineDots } from '../line-dots'
import { errorMessage, formatKixdnsVersion } from '../utils'

// 连不上面板时查询按了只会失败：先停用，横幅说为什么 / With the panel unreachable a query could only fail: disabled, the banner says why
const { down: panelDown } = useConnection()
const domain = ref('example.com')
const recordType = ref('A')
const running = ref(false)
const result = ref<DnsDiagnostic | null>(null)
const queryError = ref('')
// 查询失败是因为连不上面板：不叫人去查域名（横幅已经说了原因） / The query failed because the panel was unreachable: do not send the user to check the domain (the banner says why)
const queryPanelDown = ref(false)
const types = ['A', 'AAAA', 'CNAME', 'MX', 'NS', 'TXT', 'SOA', 'PTR']
// 记录类型用组件库的下拉框，和配置页同一个（规范 2.3） / The record type uses the kit select, the same as the config page (spec 2.3)
// 查询日志带来的类型不在常用的几种里（比如 HTTPS）就加在最后：内核认得所有标准类型 / A type brought from the query log that is not among the common ones (HTTPS, say) is appended: the kernel knows every standard type
const typeOptions = computed(() => (types.includes(recordType.value) ? types : [...types, recordType.value]).map((type) => ({ value: type, label: type })))
const domainInput = ref<HTMLInputElement | null>(null)
// 页头事实行里的「上次查询」：这一页里上一次查的域名和发出的时刻。配置版本不在诊断结果里，
// 也没有页面之间共享的状态带着它，所以这里不写、不猜。
// The header's 上次查询 fact: the domain this page last queried and when it was sent. The config
// version is in neither the diagnostics result nor any state shared between pages, so it is
// neither shown nor guessed.
const lastRun = ref<{ domain: string; time: string } | null>(null)
// 事实行另外两项：正在跑的配置版本和内核版本，查一次就够；拿不到就不显示，不编造 / Two more facts: the running config version and the kernel build, fetched once; left out when unavailable, never invented
// 页头的配置版本是面板的版本号（按正在运行的内容对上历史版本），和配置页一致 / The header's config version is the panel's number (the running content matched against the history), as on the config page
const activeSha = ref<string | null>(null)
const versions = ref<ConfigVersion[]>([])
const runningVersion = computed(() => runningVersionId(activeSha.value, versions.value))
// 手机页头一行放不下长域名：超过 20 个字符的截短，完整的在宽屏的事实行和结果里 / A phone header line cannot hold a long domain: one over 20 characters is shortened; the full one is in the wide facts row and the result
const shortDomain = (domain: string) => (domain.length > 20 ? `${domain.slice(0, 19)}…` : domain)
const kernelLabel = ref('')
// 客户端 IP：内核 p28 起可以假装查询来自某个客户端，按客户端分流的规则才测得出来；内核不支持时不出现
// Client IP: from kernel p28 a query can pretend to come from a client, which is how per-client rules get tested; absent when the kernel lacks it
const canClient = ref(false)
const clientIp = ref('')
const clientProblem = computed(() => (clientIp.value.trim() && !isIp(clientIp.value.trim()) ? '客户端 IP 写得不对' : ''))
// 执行路径里的规则和规则组写配置页上的名字：读一次正在用的配置，只拿来对名字；读不到就照内核的名字写
// The path names rules and rule groups as the config page does: the running config is read once, only to match names; without it the kernel's names stand
const names = shallowRef<TraceNames | null>(null)
// KixDNS 没在运行时先说一句，免得查了才知道 / Say so up front when KixDNS is not running, rather than after a failed query
const stopped = ref(false)
// 起不来（服务失败、systemd 在重试）：和各页一样说「启动失败」，不说停了、不给「启动」；能退回改过的设置时指到配置页
// Not coming up (the service failed or systemd retries): 启动失败 as on every page, not stopped and with no 启动; with changed
// settings that can go back, it points to the config page
const failedUp = ref<{ rollback: boolean; writable: number | null } | null>(null)
const { starting, start } = useServiceStart()
async function startKixdns(): Promise<void> {
  // 等完先读运行状态（见下面登记的重读），再说结果：刚启动的内核报什么能力要重新问（客户端 IP 那一栏靠它）；起不来时提示条先换成
  // 「启动失败」，不另弹提示 / The runtime state is read after the wait (the read registered below), before the outcome is said: the
  // freshly started kernel is asked for its capabilities (the client IP field depends on them); not coming up, the notice turns to
  // 启动失败 first with no toast
  await start()
}
// 运行状态：在不在跑、起没起来、支持哪些能力、跑的是哪一份。起不来时每 5 秒读的只有这两样；上一次没回来就不再发
// The runtime state: whether it runs or fails to come up, its capabilities, which config it runs. While it does not come up only
// these two are read every 5 seconds, and none is sent while the last is still out
let statusRead: Promise<void> | null = null
function readStatus(): Promise<void> {
  statusRead ??= (async () => {
    const [overview, service] = await Promise.allSettled([apiRequest<Overview>('/api/v1/overview'), apiRequest<ServiceStatus>('/api/v1/service')])
    const read = overview.status === 'fulfilled' ? overview.value : null
    const unit = service.status === 'fulfilled' ? service.value : null
    if (!read && !unit) return
    if (read) {
      activeSha.value = read.active_config?.sha256 ?? null
      canClient.value = Boolean(read.live && read.health?.capabilities.includes('diagnostics_trace_client_v1'))
    }
    // 首次装好就起不来时还没有概览快照（概览读不到）：照服务状态说，出路也在服务状态里
    // When it never came up there is no overview snapshot yet (the overview read fails): the service state speaks, and holds the
    // way out too
    const live = Boolean(read?.live)
    const down = !live && unit !== null && serviceTone(unit) === 'err'
    failedUp.value = down ? { rollback: Boolean(unit.restart_rollback), writable: unit.pending_writable ?? null } : null
    stopped.value = !down && (unit ? unit.active_state === 'inactive' : read?.service_active === false)
    // systemd 放弃了（failed）也不会再起来，和停着一样算 / systemd giving up (failed) will not come back either, so it counts as stopped
    noteRead(live, unit ? ['inactive', 'failed'].includes(unit.active_state) : read?.service_active === false)
  })().finally(() => { statusRead = null })
  return statusRead
}
// 页头的版本和「按草稿单独跑一次」都靠这几样；配置写进了新版本就重读 / The header's version and the draft trial rely on these; re-read when a new config version is written
async function readPage(): Promise<void> {
  const [, kernel, config, history] = await Promise.allSettled([readStatus(), apiRequest<KixdnsKernel>('/api/v1/kixdns/kernel'), apiRequest<ConfigDocument>('/api/v1/config'), apiRequest<ConfigVersions>('/api/v1/config/versions')])
  if (history.status === 'fulfilled') versions.value = history.value.versions
  if (kernel.status === 'fulfilled' && kernel.value.binary_present) kernelLabel.value = formatKixdnsVersion(kernel.value.active)
  if (config.status === 'fulfilled') {
    try { names.value = traceNames(readConfig(config.value.content).model) } catch { names.value = null }
  }
}
const onConfigWritten = () => void readPage()
// 查询日志的「用诊断再测一次」带着域名、类型和客户端来（?domain=&type=&client=）：填好就查，参数用完就去掉
// The query log's 用诊断再测一次 arrives with the domain, type and client (?domain=&type=&client=): filled in and run, the parameters dropped once used
const route = useRoute()
const router = useRouter()
function takeAsked(): boolean {
  const asked = typeof route.query.domain === 'string' ? route.query.domain.trim() : ''
  if (!asked) return false
  domain.value = asked
  const type = typeof route.query.type === 'string' ? route.query.type.trim().toUpperCase() : ''
  if (/^[A-Z0-9]{1,10}$/.test(type)) recordType.value = type
  if (typeof route.query.client === 'string') clientIp.value = route.query.client.trim()
  void router.replace({ query: {} })
  return true
}
onMounted(() => {
  window.addEventListener(CONFIG_WRITTEN_EVENT, onConfigWritten)
  const asked = takeAsked()
  // 客户端那一栏要等内核报了能力才出现，所以先读页面再查 / The client field appears only once the kernel reports the capability, so the page is read before the run
  void readPage().then(() => { if (asked) void run() })
})
onBeforeUnmount(() => window.removeEventListener(CONFIG_WRITTEN_EVENT, onConfigWritten))
// 提示条在说起不来：别处带来的「启动失败」提示收起，这一页等出来的也不另弹；起不来时每 5 秒看一次，systemd 哪次重试起来了，
// 提示条跟着收 / The notice says it does not come up: a 启动失败 toast brought from elsewhere is dismissed, and one this page waited
// out is not raised; while it does not come up the page looks every 5 seconds, so the notice goes once a systemd retry comes up
watch(() => failedUp.value !== null, (shown) => { downShownHere.value = shown }, { immediate: true, flush: 'sync' })
// 刚连上还没连着两次读到时也接着看：起不来的循环里碰上一次短暂应答不就此停下 / Also while reachable but not yet seen twice in
// a row: one brief answer inside a loop that never comes up does not stop it
let downTimer: number | undefined
watch(() => failedUp.value !== null || backUnconfirmed.value, (watching) => {
  window.clearInterval(downTimer)
  downTimer = watching ? window.setInterval(() => { void readStatus() }, 5000) : undefined
}, { immediate: true })
// 别的页面发起的启动、重启、退回结束时，这一页也先重读运行状态再说结果 / When a start, restart or rollback sent from another page
// ends, this page also reads the runtime state again before the outcome is said
// 不搭还在路上的那次读：它可能是在服务端看出起不来之前发的 / Not riding on a read still out: it may have been sent before the
// server saw it not coming up
const stopReading = readBeforeTelling(async () => { await statusRead?.catch(() => undefined); await readStatus() })
onBeforeUnmount(() => { window.clearInterval(downTimer); stopReading(); downShownHere.value = false })
const clock = (date: Date) => date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
const steps = computed(() => result.value?.trace_supported ? result.value.trace : [])
// 回答里的地址和客户端的地区：结果一出来先用记住的，其余去问面板；又查了一次，晚到的作废。只标上游给的回答
// Regions for the answer's addresses and the client: the remembered ones as soon as the result shows, the rest asked of the panel;
// a late answer is void once another query runs. Only upstream answers are marked
const regions = shallowRef(new Map<string, IpRegion | null>())
const addressOf = (raw: string) => {
  const fields = parseDnsAnswer(raw)
  return fields && ['A', 'AAAA'].includes(fields.type) && isIp(fields.data) ? fields.data : null
}
watch(result, (value) => {
  const addresses = value
    ? [...(answeredByUpstream(value.trace) ? value.answers.map(addressOf).filter((ip): ip is string => ip !== null) : []), ...(value.client_ip ? [value.client_ip] : [])]
    : []
  regions.value = knownRegions(addresses)
  if (!value || regions.value.size === new Set(addresses).size) return
  void lookupRegions(addresses).then((found) => {
    if (result.value === value) regions.value = found
  })
})
const answers = computed(() => {
  const upstream = result.value ? answeredByUpstream(result.value.trace) : false
  return result.value?.answers.map((raw) => {
    const address = upstream ? addressOf(raw) : null
    return { raw, fields: parseDnsAnswer(raw), region: address ? regionText(regions.value.get(address)) : '' }
  }) ?? []
})
const successful = computed(() => result.value !== null && isDnsSuccess(result.value.response_code))
const codeName = computed(() => (result.value ? responseCodeName(result.value.response_code) : ''))
// 状态点只说结果：有应答绿，域名不存在灰，服务端出错红 / The dot speaks only of the outcome: answered green, no such domain grey, a server-side failure red
const dotClass = computed(() => (successful.value ? '' : codeName.value === 'NXDOMAIN' ? 'diag-dot--nx' : 'ui-dot--err'))
const rawOpen = ref(false)
// 记录都同一类型、同一 TTL 时只在事实行里写一次，否则跟在每条后面。
// When every record shares one type and TTL it is stated once in the facts line; otherwise after each record.
const uniformMeta = computed(() => {
  const fields = answers.value.map((answer) => answer.fields)
  if (!fields.length || fields.some((field) => !field)) return null
  const types = new Set(fields.map((field) => field!.type))
  const ttls = new Set(fields.map((field) => field!.ttl))
  return types.size === 1 && ttls.size === 1 ? { type: [...types][0]!, ttl: [...ttls][0]! } : null
})
// 值都不长时横排成大字；有长 TXT 或认不出的原串时竖排、正常字号。
// Short values flow in large type; a long TXT or an unparsed record stacks at normal size.
const leadMode = computed(() => answers.value.every((answer) => answer.fields && answer.fields.data.length <= 45))
// 类型、TTL 不全一样时（常见的是先一条 CNAME 再是地址）一条一行，各条的类型、TTL（和地区）跟在后面；横排时各条的说明挤成一串，分不清哪句说哪条
// When types or TTLs differ (commonly a CNAME, then the addresses) each record takes its own line with its type and TTL (and region) after
// it; flowed in one line, each record's notes ran together and no one could tell which belonged to which
const rowsMode = computed(() => leadMode.value && !uniformMeta.value)
// 执行路径的每一行：一句话、一行细节、语气和时刻。连着的未命中规则并成一行。
// Each row of the path: a sentence, a detail line, a tone and a time. Consecutive missed rules share one row.
const rows = computed(() => {
  // 记着上一次转给了谁，上游应答时就不用再写一遍地址。 / Remember the last forward target so the reply need not repeat the address.
  let target: string | null = null
  const asks = asksUpstream(steps.value)
  const shown = hidePlumbing(steps.value, names.value)
  const forwards = forwardStates(shown)
  return groupTrace(shown).map((row) => {
  if (row.kind === 'step') {
    // 只有命中规则这一步打勾：它定下了请求怎么走；应答成功是结果栏的事，节点用普通的点
    // Only the matched-rule step gets a check, since it decides the route; a successful reply belongs to the result band, so its node is a plain dot
    const view = { ...describeStep(row.step, { target, names: names.value, asksUpstream: asks, ...forwards.get(row.step), clientRegion: (result.value?.client_ip && clientRegionText(regions.value.get(result.value.client_ip))) || undefined }), tone: traceTone(row.step), decides: row.step.stage === 'rule' && row.step.status === 'matched', idle: traceIdle(row.step), elapsed: (row.sent ?? row.step).elapsed_ms }
    target = forwardTarget(row.sent ?? row.step) ?? target
    return view
  }
  const missed: TextPart[] = row.steps.flatMap((step, index) => [...(index ? [{ text: '、' }] : []), ...ruleName(step.label, names.value, detailValue(step.detail, '管线'))])
  return { lead: [{ text: missedRulesText(row.steps.length) }], note: missed, tone: 'neutral' as const, decides: false, idle: true, elapsed: row.steps[row.steps.length - 1]!.elapsed_ms }
  })
})

const examples = [{ domain: 'www.example.com', type: 'A' }, { domain: 'example.com', type: 'AAAA' }, { domain: 'example.org', type: 'MX' }]
function tryExample(example: { domain: string; type: string }): void {
  domain.value = example.domain
  recordType.value = example.type
  void run()
}

async function run(): Promise<void> {
  if (running.value || clientProblem.value) return
  const query = domain.value.trim()
  const client = canClient.value ? clientIp.value.trim() : ''
  // 查完焦点回到域名框，改个域名就能再查。回车提交时它本来就在那里；点按钮的话桌面上也放回去，
  // 手机上不放——那会把键盘弹出来盖住结果。
  // After the run the focus returns to the domain field so the next query is one edit away. On an
  // Enter submit it is already there; after a button click it goes back on a desktop but not on a
  // phone, where that would raise the keyboard over the result.
  const keepFocus = document.activeElement === domainInput.value || !window.matchMedia('(pointer: coarse)').matches
  running.value = true
  result.value = null
  rawOpen.value = false
  queryError.value = ''
  lastRun.value = { domain: query, time: clock(new Date()) }
  try {
    result.value = await apiRequest<DnsDiagnostic>('/api/v1/diagnostics/dns', {
      method: 'POST',
      ...jsonBody({ domain: query, record_type: recordType.value, ...(client ? { client_ip: client } : {}) }),
    })
  } catch (error) {
    // 失败写在结果的位置上就够了，再弹一条不会自己消失的提示是说两遍 / The failure in the result's place is enough; a toast that never clears would say it twice
    queryError.value = errorMessage(error)
    queryPanelDown.value = isPanelDown(error)
  } finally {
    running.value = false
    if (keepFocus) domainInput.value?.focus()
  }
}
</script>

<template>
  <div class="page diag-page">
    <UiPageHeader class="diag-heading" title="诊断">
      <template #meta>
        <!-- 事实行只写这一页有的事实：上一次查的是什么、什么时候 / The facts row states only what this page has: what was last queried and when -->
        <div class="ui-facts diag-facts">
          <div v-if="runningVersion !== null"><span class="ui-lbl">配置版本</span><b class="ui-num">#{{ runningVersion }}</b></div>
          <div v-if="kernelLabel"><span class="ui-lbl">内核</span><b class="diag-fact-kernel">{{ kernelLabel }}</b></div>
          <div><span class="ui-lbl">上次查询</span><b v-if="lastRun"><UiDotText :parts="[lastRun.domain, lastRun.time]" /></b><b v-else>还没查过</b></div>
        </div>
        <span class="ui-ph__lead ui-ph__phone"><UiDotText :parts="[...(runningVersion !== null ? [`版本 #${runningVersion}`] : []), lastRun ? `上次查询 ${shortDomain(lastRun.domain)}` : '还没查过', ...(lastRun ? [lastRun.time] : [])]" /></span>
      </template>
    </UiPageHeader>

    <!-- 查询条是这一页唯一的主操作；宽屏上它在一张白卡里，手机上三个 36 的白框直接放在底色上（手机的控件设计）。
         三样照旧同一行，窄屏上按钮只写「查询」。回车提交。
         The query bar is this page's one primary action; on a wide screen it sits in a white card, on a phone
         the three white 36 controls sit on the ground (the phone control design). The three stay on one row and
         the button just says 查询 on a narrow screen. Enter submits. -->
    <section class="diag-query-card">
      <form class="diag-query" aria-label="DNS 查询" @submit.prevent="run">
        <label class="ui-input diag-domain"><input ref="domainInput" v-model="domain" type="text" inputmode="url" maxlength="253" required placeholder="example.com" aria-label="域名" autocapitalize="none" :spellcheck="false" /></label>
        <UiSelect v-model="recordType" class="diag-record-type" :options="typeOptions" label="查询类型" />
        <label v-if="canClient" class="ui-input diag-client" :class="{ 'is-bad': clientProblem }"><input v-model="clientIp" type="text" inputmode="decimal" placeholder="客户端 IP，可不填" aria-label="客户端 IP，可以不填" :aria-invalid="Boolean(clientProblem) || undefined" :aria-describedby="clientProblem ? 'diag-client-err' : undefined" autocapitalize="none" :spellcheck="false" /></label>
        <button class="ui-btn ui-btn--primary diag-run" type="submit" :disabled="running || panelDown" :aria-label="running ? '正在查询' : '执行查询'"><LoaderCircle v-if="running" class="diag-spinner" :size="16" aria-hidden="true" /><span class="diag-run-desktop">{{ running ? '正在查询…' : '执行查询' }}</span><span class="diag-run-mobile" aria-hidden="true">{{ running ? '查询中' : '查询' }}</span></button>
      </form>
      <p v-if="clientProblem" id="diag-client-err" class="ui-field-error diag-client-err">{{ clientProblem }}</p>
    </section>

    <!-- KixDNS 停着时先说一句，并且就地能启动 / When KixDNS is stopped, say so first and offer to start it here -->
    <div v-if="failedUp" class="ui-notice ui-notice--err" role="status"><CircleX :size="16" aria-hidden="true" /><span>KixDNS 启动失败</span><small>{{ failedUp.rollback ? '可能是改过的设置让 KixDNS\u00a0起不来，可以退回。' : failedUp.writable ? `版本\u00a0#${failedUp.writable}\u00a0还没写进配置文件，可以到配置页写进去。` : '起不来的原因在运行日志里。' }}</small><RouterLink class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" :to="failedUp.rollback || failedUp.writable ? '/config?section=settings' : '/logs?view=runtime'">{{ failedUp.rollback || failedUp.writable ? '去配置页' : '查看日志' }}</RouterLink></div>
    <div v-else-if="stopped" class="ui-notice ui-notice--off" role="status"><Power :size="16" aria-hidden="true" /><span>KixDNS 已停止</span><small>启动后才能查询。</small><button class="ui-btn ui-btn--secondary ui-btn--sm ui-notice__action" type="button" :disabled="starting" :aria-busy="starting || undefined" @click="startKixdns"><span v-if="starting" class="ui-spin" aria-hidden="true"></span>启动 KixDNS</button></div>
    <!-- 等待时给骨架而不是转圈：骨架的分块和结果一致，数据到达时版面不跳。 -->
    <div v-if="running" class="diag-skeleton" role="status" aria-label="正在等待 DNS 响应">
      <div class="sk diag-skeleton-verdict"></div>
      <div class="sk diag-skeleton-card"></div>
    </div>
    <!-- 查询途中连不上面板：顶上的横幅已经说了原因，这里只说这次没做完、连上后再查 / The panel dropped mid-query: the banner already says why, so this only says the query did not finish and to run it again once connected -->
    <div v-else-if="queryError" class="diag-error" role="alert"><TriangleAlert :size="20" /><div><h2>{{ queryPanelDown ? '查询没有做完' : '查询失败' }}</h2><p>{{ queryPanelDown ? '连上面板后再查一次。' : queryError }}</p><small v-if="!queryPanelDown">检查域名或服务状态后可重新查询。</small></div></div>
    <div v-else-if="result" class="diagnostic-result diag-result">
      <!-- 每一块只回答一个问题：上面的结果卡回答「结果是什么」——响应码、回答、一行事实；
           下面的执行路径回答「怎么走的」。命中的规则在路径里带绿色对勾。
           Each block answers one question: the result card says what came back (code, answers,
           a line of facts); the path below says how. The path marks the matched rule with a green check. -->
      <section class="ui-card diag-outcome" aria-label="查询结果">
        <div class="diag-outcome-head">
          <!-- 结论先读：状态点加响应码，然后是回答；原始响应的开关在这一行的右端 / The verdict reads first: a status dot and the response code, then the answers; the raw-response toggle ends the line -->
          <p class="diag-status" role="status"><span class="ui-dot" :class="dotClass" aria-hidden="true"></span><code class="diag-code">{{ codeName }}</code></p>
          <div v-if="answers.length" class="diag-records" :class="{ 'diag-records--stack': !leadMode, 'diag-records--rows': rowsMode, 'ui-dots': leadMode && !rowsMode }">
            <span v-for="(answer, index) in answers" :key="index" class="diag-answer-row">
              <span class="diag-record" :title="answer.fields ? answer.fields.owner + ' · ' + answer.fields.dnsClass : undefined">{{ answer.fields?.data ?? answer.raw }}<span v-if="answer.region && uniformMeta" class="ui-region">{{ answer.region }}</span></span>
              <span v-if="answer.fields && !uniformMeta" class="diag-record-meta"><UiDotText :parts="[...(answer.region ? [answer.region] : []), answer.fields.type, `TTL ${answer.fields.ttl} 秒`]" /></span>
              <span v-else-if="!answer.fields" class="diag-record-meta">原始记录</span>
            </span>
          </div>
          <p v-else class="diag-empty-answers">没有返回记录</p>
          <button type="button" class="diag-raw-toggle" :aria-expanded="rawOpen" aria-controls="diag-raw" @click="rawOpen = !rawOpen">原始响应<ChevronDown :size="16" aria-hidden="true" /></button>
        </div>
        <!-- 一行事实：类型、TTL，截断了才说。耗时在执行路径最后一行的右端；没有路径时才写在这里，连同问的是哪台服务器
             One line of facts: type and TTL, truncation only when it happened. The time ends the path's last row; only without a path does it go here, with the server asked -->
        <p v-if="uniformMeta || result.truncated || !steps.length" class="ui-dots diag-outcome-facts"><template v-if="!steps.length"><span>{{ formatElapsed(result.elapsed_ms) }}</span></template><template v-if="uniformMeta"><span>{{ uniformMeta.type }}</span><span>TTL {{ uniformMeta.ttl }} 秒</span></template><span v-if="result.truncated">已截断</span><span v-if="!steps.length">服务器 {{ result.server }}</span></p>
        <div v-if="rawOpen" id="diag-raw" class="diag-raw-response"><p v-if="!answers.length">没有返回记录</p><pre v-for="(answer, index) in result.answers" :key="index">{{ answer }}</pre></div>
      </section>

      <!-- 执行路径卡：概览那套小标签，下面一句说时间是累计的；读数字之前先知道这一点。
           The path card: the overview's small label, then one line saying the times are cumulative, read before the numbers. -->
      <section v-if="result.trace_supported" class="ui-card diag-trace">
        <h2 class="ui-card__label">执行路径</h2>
        <p class="diag-card-note">{{ steps.length ? '内核实际走过的步骤，时间从请求开始累计。' : '内核实际走过的步骤' }}</p>
        <!-- 每步的细节直接摊开：要点开才看得到的信息，等于没有显示。
             未命中的步骤灰掉但仍然占位——「没走缓存」本身就是信息。 -->
        <!-- 每一步是一句话，名字单独标出；以前是「阶段名 + 内核标签」，标签本身是句子时就说两遍。
             Each step is one sentence with names marked as literals; "stage + kernel label" said things twice when the label was already a sentence. -->
        <!-- 步骤用组件库的「结果说明」，配置页的测试域名也用同一套 / Steps use the kit's explanation, shared with the config page's tester -->
        <ol v-if="rows.length" class="ui-steps">
          <li v-for="(row, index) in rows" :key="index" class="ui-step" :class="[row.tone === 'success' && row.decides ? 'ui-step--ok' : row.tone === 'danger' ? 'ui-step--err' : row.tone === 'warning' ? 'ui-step--warn' : '', { 'ui-step--idle': row.idle }]">
            <span class="ui-step__time">{{ formatElapsed(row.elapsed) }}</span>
            <span class="ui-step__mark" aria-hidden="true"><Check v-if="row.tone === 'success' && row.decides" :size="12" /><X v-else-if="row.tone === 'danger'" :size="12" /><i v-else></i></span>
            <div class="ui-step__body">
              <p class="ui-step__what"><template v-for="(part, at) in row.lead" :key="at"><span v-if="part.literal" class="ui-step__lit">{{ part.text }}</span><template v-else>{{ part.text }}</template></template></p>
              <p v-if="row.note.length" v-line-dots class="ui-step__why"><template v-for="(run, at) in noteRuns(row.note)" :key="at"><template v-if="run.space">{{ ' ' }}</template><span v-if="run.part.label" class="ui-step__pair">{{ run.part.label }} <span v-if="run.part.literal" class="ui-step__lit">{{ run.part.text }}</span><template v-else>{{ run.part.text }}</template><span v-if="run.part.region" class="ui-region">{{ run.part.region }}</span><span v-if="run.dot" data-line-dot>&nbsp;·</span></span><template v-else><span v-if="run.part.literal" class="ui-step__lit">{{ run.part.text }}</span><template v-else>{{ run.part.text }}</template><span v-if="run.dot" data-line-dot>&nbsp;·</span></template></template></p>
            </div>
          </li>
        </ol>
        <p v-else class="diag-note">这次查询没有返回执行路径。</p>
        <p v-if="result.trace_truncated" class="diag-trace-warning">执行路径不完整，只显示了前面一部分。</p>
      </section>
      <section v-else class="ui-card diag-trace-unavailable">
        <UiEmpty :icon="Network" title="当前内核仅支持基础查询" desc="更新内核后可以看到命中了哪条规则、问了哪个上游。" />
      </section>
    </div>
    <!-- 空页面和别的卡片一样从内容左边读起：小标签、一句说明，下面三个能直接点的例子是一行一个的列表，不是居中的一小撮
         The empty page reads from the content edge like every other card: a small label, one line, then three examples to tap as a list of rows rather than a centred cluster -->
    <section v-else class="ui-card diag-placeholder">
      <h2 class="ui-card__label">从一次查询开始</h2>
      <p class="diag-card-note">看回答、命中了哪条规则、问了哪个上游。可以先试一个例子：</p>
      <ul class="diag-tries">
        <li v-for="example in examples" :key="example.domain + example.type"><button class="diag-try" type="button" :disabled="panelDown" @click="tryExample(example)"><span class="diag-try__domain">{{ example.domain }}</span><span class="diag-try__type">{{ example.type }}<ChevronRight :size="16" aria-hidden="true" /></span></button></li>
      </ul>
    </section>
  </div>
</template>

<style>
/* 诊断页只引用 tokens.css 的变量；零件来自 components.css，这里只管排版和三张卡片的样子。
   Tokens only; the parts come from components.css and this lays them out and draws the three cards. */
/* 和概览同一个节奏：块与块隔 24，页头下面不再另加 / The overview's rhythm: blocks 24 apart, nothing extra under the header */
.diag-page { min-width: 0; display: grid; gap: var(--s-5); align-content: start; }
.diag-page > .ui-ph { margin-bottom: 0; }
/* 事实行：标签在上、值在下，和概览一样 / The facts row: label over value, as on the overview */
.diag-facts { flex: 1 1 100%; margin-top: var(--s-1); }

/* 查询条：宽屏上在一张白卡里，左右 24、上下 12，和规则页卡片里的工具行一样 / The query bar: on a wide screen in a white card, 24 at the sides and 12 above and below, like the toolbar row in the rules page's card */
@media (min-width: 641px) { .diag-query-card { padding: var(--s-3) var(--s-5); border-radius: var(--r-3); background: var(--l-surface); box-shadow: var(--shadow-card); } }
.diag-query { display: grid; grid-template-columns: minmax(0, 1fr) 7rem auto; gap: var(--s-2); }
/* 有客户端 IP 时多一列，在记录类型和按钮之间 / With the client IP there is one more column, between the record type and the button */
.diag-query:has(.diag-client) { grid-template-columns: minmax(0, 1fr) 7rem 12rem auto; }
/* 861–1023 有侧栏，卡片窄：域名框不比客户端 IP 窄，客户端 IP 单独一行（和手机一样排在最后） / 861–1023 has the sidebar and a narrow card: the domain never gets narrower than the client IP, which takes its own row at the end as on phones */
@media (min-width: 861px) and (max-width: 1023px) {
  .diag-query:has(.diag-client) { grid-template-columns: minmax(0, 1fr) 7rem auto; }
  .diag-client { grid-column: 1 / -1; grid-row: 2; }
}
.diag-client.is-bad { border-color: var(--err-l); }
.diag-client-err { margin: var(--s-2) 0 0; }
.diag-run-mobile { display: none; }
.diag-spinner { animation: ui-spin var(--m-spin) linear infinite; }

/* 结果卡：第一行是结论（状态点 + 响应码）和回答，右端是原始响应的开关；下面一行事实
   The result card: the verdict (dot + code) and the answers on the first line with the raw-response toggle at its end; a line of facts below */
.diag-outcome { display: grid; gap: var(--s-2); padding: var(--s-4) var(--s-5) var(--s-5); }
.diag-outcome-head { display: flex; flex-wrap: wrap; align-items: baseline; gap: var(--s-1) var(--s-4); }
.diag-status { display: inline-flex; align-items: center; gap: var(--s-2); margin: 0; line-height: var(--lh-tight); }
.diag-code { color: var(--l-ink); font-family: var(--f-body); font-size: var(--t-4); font-weight: var(--w-bold); }
.diag-dot--nx { background: var(--l-ink-2); }
/* 解析出的记录是这一行的主角：大一号的粗字；两条记录之间一个分隔点 / The records lead the line, a size up and bold; a separator dot between two records */
.diag-records { display: flex; flex-wrap: wrap; align-items: baseline; gap: var(--s-1) var(--s-2); min-width: 0; }
/* 横排时用组件库的 ui-dots：折行时点不落在行首；行里的项不能是 inline-flex / Flowed records use the kit's ui-dots, so a wrap never starts a line
   with a dot; the items must not be inline-flex there */
.diag-records.ui-dots { column-gap: var(--dots-gap); }
.diag-records.ui-dots > .diag-answer-row { display: block; }
.diag-records.ui-dots > .diag-answer-row::before { font-weight: var(--w-normal); }
.diag-records--stack, .diag-records--rows { flex-basis: 100%; flex-direction: column; order: 5; }
.diag-answer-row { display: inline-flex; flex-wrap: wrap; align-items: baseline; gap: 0 var(--s-2); min-width: 0; }
.diag-record { max-width: 100%; color: var(--l-ink); font-size: var(--t-4); font-weight: var(--w-bold); white-space: pre-wrap; overflow-wrap: anywhere; }
.diag-records--stack .diag-record { font-size: var(--t-3); font-weight: var(--w-normal); }
.diag-record-meta { color: var(--l-ink-3); font-size: var(--t-2); }
.diag-empty-answers { margin: 0; color: var(--l-ink-2); font-size: var(--t-3); }
.diag-outcome-facts { margin: 0; color: var(--l-ink-3); font-size: var(--t-2); }
.diag-raw-toggle { display: inline-flex; align-items: center; gap: var(--s-1); min-height: var(--h-sm); margin-left: auto; padding: 0; border: 0; background: none; color: var(--l-ink-2); font: inherit; font-size: var(--t-2); cursor: pointer; }
.diag-raw-toggle svg { color: var(--l-ink-3); transition: transform var(--m-base) var(--ease-spring); margin-right: -3px; } /* 向下箭头的墨迹右边对齐内容边 / The chevron's ink ends on the content edge */
.diag-raw-toggle[aria-expanded="true"] svg { transform: rotate(180deg); }
.diag-raw-response { display: grid; gap: var(--s-1); margin-top: var(--s-2); }
.diag-raw-response p { margin: 0; color: var(--l-ink-3); font-size: var(--t-2); }
.diag-raw-response pre { margin: 0; padding: var(--s-2) var(--s-3); border-radius: var(--r-2); background: var(--l-sunk); color: var(--l-ink); font-family: var(--f-mono); font-size: var(--t-2); white-space: pre-wrap; overflow-wrap: anywhere; }

/* 执行路径和空状态：概览的卡片结构——小标签、一句说明、然后是行 / The path and the empty state: the overview's card anatomy, a small label, one line, then rows */
.diag-trace, .diag-placeholder, .diag-trace-unavailable { padding: var(--s-4) var(--s-5) var(--s-5); }
.diag-card-note { margin: var(--s-1) 0 0; color: var(--l-ink-3); font-size: var(--t-2); }
.diag-trace > .ui-steps { margin-top: var(--s-3); }
.diag-note, .diag-trace-warning { margin: 0; color: var(--l-ink-3); font-size: var(--t-2); }
.diag-trace > .diag-note { margin-top: var(--s-3); }
.diag-trace-warning { margin-top: var(--s-2); color: var(--warn-l); }
/* 例子是一行一个的列表，细线隔开；最后一行自带下半截空白，卡片底边只补 8 / Examples are rows between hairlines; the last row brings its own lower blank, so the card adds only 8 below */
.diag-placeholder { padding-bottom: var(--s-2); }
.diag-tries { display: grid; margin: var(--s-2) 0 0; padding: 0; list-style: none; }
.diag-tries > li + li { border-top: 1px solid var(--l-hair); }
.diag-try { width: 100%; min-height: var(--h-touch); display: flex; align-items: center; justify-content: space-between; gap: var(--s-4); padding: 0; border: 0; background: none; color: var(--l-ink); font: inherit; text-align: left; cursor: pointer; }
.diag-try__type { display: inline-flex; align-items: center; gap: var(--s-2); color: var(--l-ink-2); font-size: var(--t-2); }
.diag-try__type svg { margin-right: -5px; }
@media (hover: hover) { .diag-try:hover .diag-try__domain { text-decoration: underline; text-decoration-color: var(--l-line-strong); text-underline-offset: 3px; } }

.diag-result { display: grid; gap: var(--s-5); }

.diag-error { display: flex; align-items: flex-start; gap: var(--s-3); padding: var(--s-4) var(--s-5); border: 1px solid var(--err-line-l); border-radius: var(--r-3); background: var(--err-tint-l); color: var(--err-l); }
.diag-error h2 { margin: 0; font-size: var(--t-4); }
.diag-error p { margin: var(--s-2) 0 0; font-size: var(--t-3); overflow-wrap: anywhere; }
.diag-error small { display: block; margin-top: var(--s-2); color: var(--l-ink-3); font-size: var(--t-1); }

/* 骨架的分块照抄结果：一张矮的结果卡、一张高的路径卡 / The skeleton copies the result: a short result card and a tall path card */
.diag-skeleton { display: grid; gap: var(--s-5); }
.diag-skeleton > .sk { border-radius: var(--r-3); }
.diag-skeleton-verdict { height: calc(var(--s-8) + var(--s-5)); }
.diag-skeleton-card { min-height: calc(var(--s-8) * 4); }

@media (max-width: 640px) {
  .diag-page, .diag-result, .diag-skeleton { gap: var(--s-4); }
  /* 类型只有一到五个字母：下拉框 72，把宽度让给域名 / A type is one to five letters: a 72 select, the width goes to the domain */
  .diag-query { grid-template-columns: minmax(0, 1fr) 4.5rem auto; }
  /* 手机上客户端 IP 单独一行，排在最后 / On phones the client IP takes its own row at the end */
  .diag-query:has(.diag-client) { grid-template-columns: minmax(0, 1fr) 4.5rem auto; }
  .diag-client { grid-column: 1 / -1; grid-row: 2; }
  /* 窄格子里收一收左右留白，AAAA、CNAME 放得下 / Tighter padding in the narrow cell so AAAA and CNAME fit */
  .diag-record-type select { padding-inline: var(--s-2) calc(var(--s-2) + var(--size-icon)); }
  .diag-record-type > svg { right: var(--s-2); }
  .diag-run { padding-inline: var(--s-3); }
  .diag-run-desktop { display: none; }
  .diag-run-mobile { display: inline; }
  /* 结果卡按手机的顺序排成一列：结论、回答（大字加一句事实）、原始响应的开关 / The result card becomes one column in phone order: verdict, answers (big, then one line of facts), the raw-response toggle */
  .diag-outcome { display: flex; flex-direction: column; gap: var(--s-2); padding: var(--s-3) var(--s-4) var(--s-2); }
  .diag-outcome-head { display: contents; }
  .diag-status { order: 1; }
  .diag-records, .diag-empty-answers { order: 2; }
  .diag-outcome-facts { order: 3; }
  .diag-raw-toggle { order: 4; position: relative; margin-left: 0; align-self: flex-start; min-height: var(--h-sm); }
  .diag-raw-toggle::before { position: absolute; inset: calc((var(--h-touch) - var(--h-sm)) / -2) 0; content: ''; }
  .diag-raw-response { order: 5; margin-top: 0; }
  .diag-trace, .diag-placeholder, .diag-trace-unavailable { padding: var(--s-3) var(--s-4) var(--s-4); }
  .diag-placeholder { padding-bottom: var(--s-1); }
}
</style>
