<script setup lang="ts">
import { ChevronLeft, ChevronRight, Plus, Search, X } from '@lucide/vue'
import UiHelp from '../ui/UiHelp.vue'
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { useRoute } from 'vue-router'
import { SETTING_SECTIONS, geoSummary, settingSections, settingVisible, type SettingField, type SettingSection } from '../../config-editor/schema'
import type { GlobalSettings } from '../../config-editor/types'
import GeoDataEditor from './GeoDataEditor.vue'
import UiDotText from '../ui/UiDotText.vue'
import { vSwap } from '../../ui/motion'

const settings = defineModel<GlobalSettings>({ required: true })
// 配置格式版本不在 settings 里；它只有一项，放在「基础与监听」最后，不单独成组。
// The config format version lives outside settings; being a single field it closes 基础与监听 rather than forming a group of its own.
const version = defineModel<string | undefined>('version')
// changed：草稿里改过的设置 key（格式版本是 version），那一行和它的分组画墨点 / changed: setting keys the draft changed (the format version is version); the row and its group get an ink dot
// hiddenKeys：由别处接管的设置不在这里出现（新配置页里「默认上游」由「其余请求」决定）；
// lead：排在最前面的一组，内容由使用方经 #lead 插槽给出。两样都可以不给。
// hiddenKeys: settings owned elsewhere stay out of this list (in the new config page 其余请求 decides the default upstream);
// lead: a group listed first whose rows the caller supplies through the #lead slot. Both are optional.
// problems：使用方查出来写得不对的设置，key 对一句说法：框标红，说法写在框下面（和别处的出错一样）
// problems: settings the caller found written wrong, key to one sentence: the box turns red with the sentence under it (as errors do elsewhere)
// commit：文字框写完（离开这一格、按回车）时由使用方整理一遍的设置，key 对整理的办法（默认上游补端口）
// commit: text settings the caller tidies once written (leaving the box, pressing Enter), key to how (默认上游 takes its ports)
// tail：排在最后的一组，内容由使用方经 #tail 插槽给出（「查询日志」是面板自己的设置，不在配置里）；search 是搜得到它的词
// tail: a group listed last whose content the caller supplies through the #tail slot (查询日志 is the panel's own setting,
// not part of the config); search holds the words that find it
// warnings：照样能用、却值得知道的设置，key 对一句说法，写在框下面，不标红；同一项有 problems 时只说 problems
// warnings: settings that work yet are worth knowing about, key to one sentence under the box, not in red; problems win for the same key
// capabilities：内核报的配置能力，决定哪些设置列出来、怎么读（见 settingSections）
// capabilities: the kernel's config capabilities, deciding which settings are listed and how they read (see settingSections)
const props = defineProps<{
  changed?: ReadonlySet<string>
  hiddenKeys?: readonly string[]
  lead?: { id: string; title: string; description: string; summary: string[]; changed?: boolean; help?: string }
  tail?: { id: string; title: string; description: string; summary: string[]; search: string }
  problems?: Readonly<Record<string, string>>
  warnings?: Readonly<Record<string, string>>
  commit?: Readonly<Record<string, (value: string) => string>>
  capabilities?: readonly string[]
}>()
const problemId = (field: SettingField) => `settings-problem-${field.key}`
// 正在打字的那一格不说错（打到一半总是错的，「8」也会被说成写错了）：离开这一格、按回车、在框里按 Ctrl+S 时才说，和条件的出错一样。
// 不是在这里打出来的（读进来的、JSON 里改的）照常当场说
// The box being typed in says no mistake (half-typed text is always wrong, even 「8」 would be called one): it says so once the box is left,
// on Enter, or on Ctrl+S inside it, as conditions do. A value not typed here (read in, edited in the JSON) is told at once as usual
const typing = reactive(new Set<string>())
const problemFor = (field: SettingField): string | undefined => (typing.has(field.key) ? undefined : props.problems?.[field.key])
const warningFor = (field: SettingField): string | undefined => (problemFor(field) ? undefined : props.warnings?.[field.key])
const warningId = (field: SettingField) => `settings-warning-${field.key}`
const describedBy = (field: SettingField): string | undefined => (problemFor(field) ? problemId(field) : warningFor(field) ? warningId(field) : undefined)
const shown = (field: SettingField) => !props.hiddenKeys?.includes(field.key)
// 列出来、能改：开关打开了的，或者写错了的——开关关着的设置写错了内核照样不收，藏起来就看不到哪里要改；正在改的那一格改对了也等离开再收起
// Listed and editable: one whose switch is on, or one written wrong — the kernel refuses a wrong setting even with its switch off, and
// hidden it would show nowhere what to fix; the box being edited waits until it is left before going, even once put right
const editing = reactive(new Set<string>())
const listed = (field: SettingField) => settingVisible(field, settings.value) || Boolean(props.problems?.[field.key]) || editing.has(field.key)
const search = ref('')
const searchInput = ref<HTMLInputElement>()
// 左边一列分组、右边一组设置，和解析编排的「左列表、右检查器」同一种版式；手机上先看分组列表，点进去看一组。
// Groups on the left and one group's settings on the right, the same layout as 解析编排's list and
// inspector; a phone shows the group list first and opens one group at a time.
// 网址里写了 ?group= 就打开那一组（概览页的「去开启」链到智能流控）/ A ?group= in the address opens that group (the overview's 去开启 links to flow control)
const route = useRoute()
const current = ref(SETTING_SECTIONS.some((section) => section.id === route.query.group) ? String(route.query.group) : props.lead?.id ?? 'network')
const mobileOpen = ref(false)
const mobileViewport = window.matchMedia('(max-width: 860px)')
const isMobile = ref(mobileViewport.matches)
function resize(event: MediaQueryListEvent): void { isMobile.value = event.matches }
onMounted(() => mobileViewport.addEventListener('change', resize))
onBeforeUnmount(() => mobileViewport.removeEventListener('change', resize))
const query = computed(() => search.value.trim().toLowerCase())
const allFields = SETTING_SECTIONS.flatMap((section) => section.fields)
const sections = computed(() => settingSections(props.capabilities ?? [], settings.value))

const visibleSections = computed(() => sections.value.map((section) => {
  const available = section.fields.filter(shown)
  const matches = available.filter((field) => `${section.title} ${field.label} ${field.key}`.toLowerCase().includes(query.value))
  const relatedKeys = new Set(matches.flatMap((field) => [field.key, ...dependencyKeys(field)]))
  const fields = query.value
    ? available.filter((field) => relatedKeys.has(field.key))
    : available.filter(listed)
  return { ...section, fields, matchCount: matches.length }
}).filter((section) => section.fields.length > 0))


function dependencyKeys(field: SettingField): string[] {
  return field.visibleWhen ? [field.visibleWhen] : field.visibleWhenAny ?? []
}

function open(id: string): void {
  current.value = id
  search.value = ''
  mobileOpen.value = true
}
function clearSearch(): void {
  search.value = ''
  searchInput.value?.focus()
}

function summary(section: SettingSection): string[] {
  const values = section.fields.filter((field) => settingVisible(field, settings.value) && Object.hasOwn(settings.value, field.key))
  const entries = values.slice(0, 2).map((field) => {
    const value = settings.value[field.key]
    const label = field.label.replace(/\s*\([^)]*\)$/, '')
    if (typeof value === 'boolean') return `${label} ${value ? '已开启' : '已关闭'}`
    if (value === null) return `${label} ${field.nullable ? '自动' : '未设置'}`
    if (Array.isArray(value)) return `${label} ${value.length} 项`
    // 数字照全站的写法加千分位（20,000 条） / Numbers take the site-wide thousands separator (20,000 条)
    return `${label} ${value === '' ? '留空' : typeof value === 'number' ? value.toLocaleString('en-US') : String(value)}${field.unit ? ` ${field.unit}` : ''}`
  })
  return entries.length ? entries : [section.description]
}

const GEO_GROUP = { id: 'geo', title: 'Geo 数据', description: 'GeoIP 与 GeoSite 数据的来源和自动更新' }
const GEO_KEYS = ['geoip_db_path', 'geoip_dat_path', 'geosite_data_paths']
function changedAny(keys: string[]): boolean {
  return keys.some((key) => props.changed?.has(key))
}
const groups = computed(() => [
  ...(props.lead ? [{ ...props.lead, changed: props.lead.changed ?? false }] : []),
  // 分组列表不随搜索变：它是导航，搜索只影响右边。 / The group list ignores the search: it is navigation; search only changes the pane.
  ...navSections.value.map((section) => ({
    id: section.id,
    title: section.title,
    description: section.description,
    summary: summary(section),
    // 按这一组的全部设置算，不只算现在显示的：开关关着时藏起来的那几项改过了，分组上也要有点（审计第四轮 C7）
    // Counted over every setting of the group, not only the ones shown: a changed setting hidden behind a switch that is off still marks its group (audit round 4, C7)
    changed: changedAny([...(SETTING_SECTIONS.find((item) => item.id === section.id)?.fields ?? []).map((field) => field.key), ...(section.id === 'network' ? ['version'] : [])]),
  })),
  { ...GEO_GROUP, summary: geoSummary(settings.value), changed: changedAny(GEO_KEYS) },
  ...(props.tail ? [{ ...props.tail, changed: false }] : []),
])
// 搜「查询日志」「保留」这类词时最后那一组也列出来 / Searching words such as 查询日志 or 保留 lists the closing group too
const tailMatches = computed(() => Boolean(query.value && props.tail && `${props.tail.title} ${props.tail.search}`.toLowerCase().includes(query.value)))
// 格式版本在搜索「版本」「version」时也要找得到 / The format version must turn up when searching 版本 or version
const versionMatches = computed(() => !query.value || '格式版本 version 配置文件'.includes(query.value))
const currentGroup = computed(() => groups.value.find((group) => group.id === current.value) ?? groups.value[0]!)
const navSections = computed(() => sections.value.map((section) => ({
  ...section,
  fields: section.fields.filter((field) => shown(field) && listed(field)),
})).filter((section) => section.fields.length > 0))
const currentSection = computed(() => navSections.value.find((section) => section.id === current.value))
const paneSections = computed(() => (query.value ? visibleSections.value : currentSection.value ? [currentSection.value] : []))
// 标签去掉括号里的单位（单位写进输入框里了）；说明只留真正有话说的：字段自己的说明和「要先打开谁」。
// Labels drop the bracketed unit (it sits inside the input now); the note keeps only what matters:
// the field's own description and which switch it depends on.
function labelFor(field: SettingField): string {
  return field.label.replace(/\s*\([^)]*\)$/, '')
}
function noteFor(field: SettingField): string {
  return [field.title, dependencyHint(field)].filter(Boolean).join(' ')
}
// 占位写清楚它是什么：内核默认值写「默认 …」，例子写「如 …」，两样都不是时写原来那句（「留空禁用 DoH」「自动」）（审计 T15）
// The placeholder says what it is: a kernel default reads 「默认 …」, an example 「如 …」, otherwise the field's own words (audit T15)
function placeholderFor(field: SettingField): string {
  if (field.default !== undefined && typeof field.default !== 'boolean') return `默认 ${field.default}`
  if (field.example) return `如 ${field.example}`
  return field.placeholder ?? ''
}
// 开关没写时按这一项的默认值画（照内核能力读出来的那个） / An unset switch is drawn at the field's default (as the kernel's capabilities read it)
function switchedOn(field: SettingField): boolean {
  return Boolean(settings.value[field.key] ?? field.default)
}
function booleanState(field: SettingField): string {
  const value = settings.value[field.key]
  return typeof value === 'boolean' ? '' : '默认'
}

function disabled(field: SettingField): boolean {
  return !listed(field)
}

function dependencyHint(field: SettingField): string {
  if (settingVisible(field, settings.value)) return ''
  const labels = dependencyKeys(field).map((key) => allFields.find((item) => item.key === key)?.label ?? key)
  return `先打开「${labels.join('」或「')}」`
}

function setValue(key: string, value: unknown): void {
  settings.value = { ...settings.value, [key]: value }
}

function scalarValue(field: SettingField): string | number {
  const value = settings.value[field.key]
  return typeof value === 'string' || typeof value === 'number' ? value : ''
}

function csvValue(field: SettingField): string {
  const value = settings.value[field.key]
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string').join(', ') : typeof value === 'string' ? value : ''
}

function listValue(field: SettingField): string[] {
  const value = settings.value[field.key]
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : []
}

// 清空的文字框就是没写：内核用默认值（地址、路径写成空的，内核都不收）；keepsEmpty 的照写成空的，由使用方说出要填什么
// A cleared text box means unset: the kernel takes its default (an address or path written empty is refused by the kernel); a keepsEmpty
// one stays written as empty, the caller saying what to fill in
function setText(field: SettingField, event: Event): void {
  typing.add(field.key)
  const value = (event.currentTarget as HTMLInputElement).value
  if (value === '' && !field.keepsEmpty) unset(field.key)
  else setValue(field.key, value)
}

function unset(key: string): void {
  const next = { ...settings.value }
  delete next[key]
  settings.value = next
}

// 写完一格：使用方要整理的整理一遍，整理出来不一样才换 / A box written: tidied when the caller asks, replaced only when that changes it
function commitText(field: SettingField, event: Event): void {
  typing.delete(field.key)
  const tidy = props.commit?.[field.key]
  const value = (event.currentTarget as HTMLInputElement).value
  if (tidy && tidy(value) !== value) setValue(field.key, tidy(value))
}

// 在框里按 Ctrl+S：保存不等这一格写完（它还没失去焦点），先当它写完了，保存的就是整理好的那样，写错了也当场说出来
// Ctrl+S inside the box: the save does not wait for the box to be left, so it counts as written first; what is saved is the tidied text,
// and a mistake is said at once
function saveKey(field: SettingField, event: KeyboardEvent): void {
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') commitText(field, event)
}

// 数字框里的字读不成数（打到一半的「-」「1e」）时浏览器给的值是空的：不当成清空，配置不动；离开这一格时还读不成，框里换回配置里的值，
// 看到的就是存下的
// A number box whose text reads as no number (a half-typed 「-」 or 「1e」) gives an empty value: not taken as cleared, the config is left
// alone; still unreadable when the box is left, it goes back to the config's value, so what shows is what is kept
function setNumber(field: SettingField, event: Event): void {
  const input = event.currentTarget as HTMLInputElement
  if (input.validity.badInput) return
  const raw = input.value
  if (raw === '') {
    if (field.nullable) setValue(field.key, null)
    else unset(field.key)
    return
  }
  setValue(field.key, Number(raw))
}

function settleNumber(field: SettingField, event: Event): void {
  const input = event.currentTarget as HTMLInputElement
  if (input.validity.badInput) input.value = String(scalarValue(field))
}

// 默认关、又要内核能力才有的开关，关掉就是不写这一项：不写和写 false 内核跑起来一样，而换成不认这个键的老内核时，写着的 false 照样把整份
// 配置拒收（见 schema 的 requiresCapability）；不写了，这一项在老内核上也就跟着收起
// A switch that is off by default and needs a kernel capability is un-written when turned off: unset and false run the same, while an older
// kernel that does not read the key refuses the whole config over a false written as well (see requiresCapability in the schema); un-written,
// it also goes from the form on such a kernel
function setBoolean(field: SettingField, event: Event): void {
  if (!(event.currentTarget as HTMLInputElement).checked && field.requiresCapability && field.default === false) {
    unset(field.key)
    return
  }
  setValue(field.key, (event.currentTarget as HTMLInputElement).checked)
}

function setCsv(field: SettingField, event: Event): void {
  setValue(field.key, (event.currentTarget as HTMLInputElement).value
    .split(',')
    .map((item) => item.trim().toUpperCase())
    .filter(Boolean))
}

function addListItem(field: SettingField): void {
  setValue(field.key, [...listValue(field), ''])
}

function setListItem(field: SettingField, index: number, event: Event): void {
  const next = [...listValue(field)]
  next[index] = (event.currentTarget as HTMLInputElement).value
  setValue(field.key, next)
}

function removeListItem(field: SettingField, index: number): void {
  setValue(field.key, listValue(field).filter((_, itemIndex) => itemIndex !== index))
}
</script>

<template>
  <div class="settings" :class="{ 'settings--open': mobileOpen || Boolean(query), 'settings--searching': Boolean(query) }">
    <nav class="settings-nav" aria-label="设置分组">
      <!-- 清除按钮和解析编排的搜索框同一个零件：框里的点按格，手机上 44 宽、和框里面一样高（审计第三轮 T5） / The clear button is the same part as in 解析编排's search: a cell inside the field, 44 wide and as tall as the inside on a phone (audit round 3, T5) -->
      <label class="ui-input settings-search"><Search :size="16" aria-hidden="true" /><input ref="searchInput" v-model="search" type="search" aria-label="搜索基础设置" placeholder="搜索设置" @keydown.esc.prevent="clearSearch"><button v-if="search" class="ui-input__affix" type="button" aria-label="清除设置搜索" title="清除设置搜索" @click.prevent="clearSearch"><X :size="14" aria-hidden="true" /></button></label>
      <button v-for="group in groups" :key="group.id" type="button" class="settings-nav__item" :aria-current="!query && current === group.id ? 'true' : undefined" :aria-description="group.changed ? '有修改' : undefined" @click="open(group.id)">
        <span class="settings-nav__title">{{ group.title }}<i v-if="group.changed" class="ui-dot ui-dot--ink settings-dot" aria-hidden="true"></i></span>
        <small class="settings-nav__summary"><UiDotText class="ui-dot-text--stats" :parts="group.summary" /></small>
        <ChevronRight class="settings-nav__chevron" :size="16" aria-hidden="true" />
      </button>
    </nav>

    <!-- 换一组设置：高度平滑变过去，内容淡入；搜索时一边打字一边变，不做 / Another group of settings: the height eases over and the content
         fades in; not while a search changes it keystroke by keystroke -->
    <div v-swap.block="query ? '' : current" class="settings-pane">
      <button v-if="isMobile && !query" class="ui-btn ui-btn--text settings-back" type="button" @click="mobileOpen = false"><ChevronLeft :size="16" />全部设置</button>
      <div v-if="query && !visibleSections.length && !tailMatches" class="settings-empty"><strong>没有找到匹配的设置</strong><p>试试「缓存」「超时」，也可以搜配置文件里的字段名。</p><button class="ui-btn ui-btn--secondary ui-btn--sm" type="button" @click="clearSearch">清除搜索</button></div>

      <!-- 搜索时列出所有分组里的匹配，一个分组一段；平时只显示选中的那一组。
           While searching, every group's matches, one block per group; otherwise only the selected group. -->
      <section v-for="section in paneSections" :key="section.id" class="settings-group">
        <!-- 搜索结果里每组的标题也是区块标题，和平时一组的标题一样：和下面的设置名差了字号，不只差字重（规范 1.7，审计 T10）
             Each group heading in search results is a section title, as for a single group: it differs from the setting names in size, not only weight (spec 1.7, audit T10) -->
        <header class="settings-group__head settings-group__head--lead"><h2 tabindex="-1" data-focus-landing>{{ section.title }}</h2><p v-if="section.description" class="settings-group__desc">{{ section.description }}</p></header>
        <!-- 这一组设置眼下的运行情况（入站 DoH 没起来这类），由用它的页面给 / How this group's settings are faring right now (inbound DoH not
             started and the like), given by the page using it -->
        <slot name="note" :section="section.id" />
        <div class="settings-rows">
          <!-- 一个设置一行：左边名字和一句说明，右边控件。数字的单位写在输入框里，占位写默认值。
               One setting per row: name and a one-line note on the left, the control on the right; a number's unit sits in the input and the placeholder states the default. -->
          <template v-for="field in section.fields" :key="field.key">
            <label v-if="field.type === 'boolean'" class="ui-setrow ui-setrow--toggle" :class="{ 'ui-setrow--off': disabled(field) }">
              <span class="ui-setrow__label"><span>{{ labelFor(field) }}<i v-if="changed?.has(field.key)" class="ui-dot ui-dot--ink settings-dot" aria-hidden="true"></i></span><small v-if="noteFor(field)">{{ noteFor(field) }}</small><code v-if="query" class="settings-row__key">{{ field.key }}</code></span>
              <span class="ui-switch"><small v-if="booleanState(field)">{{ booleanState(field) }}</small><input type="checkbox" role="switch" :checked="switchedOn(field)" :aria-label="field.label" :aria-description="changed?.has(field.key) ? '已修改' : undefined" :disabled="disabled(field)" @change="setBoolean(field, $event)"><i aria-hidden="true"></i></span>
            </label>
            <div v-else-if="field.type === 'list'" class="ui-setrow" :class="{ 'ui-setrow--off': disabled(field) }">
              <span class="ui-setrow__label"><span>{{ labelFor(field) }}<i v-if="changed?.has(field.key)" class="ui-dot ui-dot--ink settings-dot" aria-hidden="true"></i></span><small v-if="noteFor(field)">{{ noteFor(field) }}</small><code v-if="query" class="settings-row__key">{{ field.key }}</code></span>
              <span class="settings-list">
                <span v-for="(item, index) in listValue(field)" :key="index" class="settings-list__row"><span class="ui-input"><input type="text" :value="item" :placeholder="field.placeholder" :aria-label="`${field.label} ${index + 1}`" :disabled="disabled(field)" @input="setListItem(field, index, $event)"></span><button class="ui-icon-btn" type="button" :title="`删除${field.label} ${index + 1}`" :aria-label="`删除${field.label} ${index + 1}`" :disabled="disabled(field)" @click="removeListItem(field, index)"><X :size="16" /></button></span>
                <button class="ui-btn ui-btn--text ui-btn--sm settings-list__add" type="button" :disabled="disabled(field)" @click="addListItem(field)"><Plus :size="14" aria-hidden="true" />添加路径</button>
              </span>
            </div>
            <label v-else class="ui-setrow" :class="{ 'ui-setrow--off': disabled(field) }">
              <span class="ui-setrow__label"><span>{{ labelFor(field) }}<i v-if="changed?.has(field.key)" class="ui-dot ui-dot--ink settings-dot" aria-hidden="true"></i></span><small v-if="noteFor(field)">{{ noteFor(field) }}</small><code v-if="query" class="settings-row__key">{{ field.key }}</code></span>
              <!-- 框和出错的说法在同一格里：说法紧跟在框下面，不被左边几行说明顶下去 / The box and its error share one cell, so the error follows the box
                   directly instead of being pushed down by a several-line note on the left -->
              <span class="ui-setrow__control settings-control"><span class="ui-input">
                <input v-if="field.type === 'text'" type="text" :value="scalarValue(field)" :placeholder="placeholderFor(field)" :aria-label="field.label" :aria-description="changed?.has(field.key) ? '已修改' : undefined" :disabled="disabled(field)" :aria-invalid="Boolean(problemFor(field)) || undefined" :aria-describedby="describedBy(field)" @input="setText(field, $event)" @change="commitText(field, $event)" @focus="editing.add(field.key)" @blur="typing.delete(field.key); editing.delete(field.key)" @keydown="saveKey(field, $event)">
                <input v-else-if="field.type === 'number'" type="number" :value="scalarValue(field)" :placeholder="placeholderFor(field)" :aria-label="field.label" :aria-description="changed?.has(field.key) ? '已修改' : undefined" :min="field.min" :max="field.max" :disabled="disabled(field)" :aria-invalid="Boolean(problemFor(field)) || undefined" :aria-describedby="describedBy(field)" @input="setNumber(field, $event)" @focus="editing.add(field.key)" @blur="settleNumber(field, $event); editing.delete(field.key)">
                <input v-else type="text" :value="csvValue(field)" :placeholder="placeholderFor(field)" :aria-label="field.label" :aria-description="changed?.has(field.key) ? '已修改' : undefined" :disabled="disabled(field)" :aria-invalid="Boolean(problemFor(field)) || undefined" :aria-describedby="describedBy(field)" @input="setCsv(field, $event)">
                <em v-if="field.unit" class="ui-setrow__unit">{{ field.unit }}</em>
              </span><span v-if="problemFor(field)" :id="problemId(field)" class="ui-field-error">{{ problemFor(field) }}</span><span v-else-if="warningFor(field)" :id="warningId(field)" class="ui-field-warn">{{ warningFor(field) }}</span></span>
            </label>
          </template>
          <label v-if="section.id === 'network' && versionMatches" class="ui-setrow"><span class="ui-setrow__label"><span>格式版本<i v-if="changed?.has('version')" class="ui-dot ui-dot--ink settings-dot" aria-hidden="true"></i></span><small>KixDNS 按它判断配置的写法</small><code v-if="query" class="settings-row__key">version</code></span><span class="ui-input ui-setrow__control"><input v-model="version" type="text" aria-label="配置格式版本" :aria-description="changed?.has('version') ? '已修改' : undefined" placeholder="1.0"></span></label>
        </div>
      </section>

      <div v-if="!query && lead && current === lead.id">
        <header class="settings-group__head settings-group__head--lead"><h2>{{ lead.title }}<UiHelp v-if="lead.help" :topic="lead.help" /></h2><p v-if="lead.description" class="settings-group__desc">{{ lead.description }}</p></header>
        <div class="settings-rows"><slot name="lead" /></div>
      </div>
      <section v-if="tail && ((!query && current === tail.id) || tailMatches)" :key="`tail-${current}`" class="settings-group">
        <!-- 这一组自己的操作（保存）放在标题行右边：下面的框出错、多出几行时它不跟着动，点下去不会落空
             The group's own action (save) sits on the right of the heading row: when an error adds lines below, it stays put,
             so a press never misses -->
        <header class="settings-group__head settings-group__head--lead settings-group__head--actions">
          <div><h2 tabindex="-1" data-focus-landing>{{ tail.title }}</h2><p v-if="tail.description" class="settings-group__desc">{{ tail.description }}</p></div>
          <slot name="tail-actions" />
        </header>
        <slot name="tail" />
      </section>
      <div v-if="!query && current === 'geo'">
        <header class="settings-group__head settings-group__head--lead"><h2 tabindex="-1" data-focus-landing>{{ currentGroup.title }}</h2><p v-if="currentGroup.description" class="settings-group__desc">{{ currentGroup.description }}</p></header>
        <GeoDataEditor v-model="settings" :changed="changed" />
      </div>
    </div>
  </div>
</template>

<style scoped>
/* 基础设置只用 tokens.css 的变量：左边分组、右边一行一个设置，不画分隔线、不用装饰色条。
   Tokens only: groups on the left, one setting per row on the right; no rules and no decorative colour bars. */
/* 高度由内容决定：一组只有几项时卡片就矮，不撑出一块空白。 / Content sets the height: a short group makes a short card, not a block of blank space. */
.settings { display: grid; grid-template-columns: 240px minmax(0, 1fr); }
/* 设置窗格是一个容器：窄于 38rem 时设置行上下排（components.css 的 setrows） / The pane is a container: below 38rem the setting rows stack (setrows in components.css) */
.settings-pane { container: setrows / inline-size; }
/* 四边都是 16：搜索框和选中那一项的底色离卡片边、离分隔线一样远，和工作台的列表一样（规范 6.4，审计第六轮 T2）
   16 on every side: the search box and the selected item's fill sit as far from the divider as from the card edge, as in the workbench list (spec 6.4, audit round 6, T2) */
.settings-nav { position: sticky; top: calc(var(--app-header-height, 64px) + var(--s-4)); align-self: start; display: grid; gap: 2px; padding: var(--s-5) var(--s-4) var(--s-5) var(--s-5); }
/* 设置行里的分段控件和下面的下拉框一样占满控件列 / A segmented control in a setting row fills the control column like the selects below it */
.settings-pane :deep(.ui-setrow__control > .ui-seg) { display: flex; }
.settings-pane :deep(.ui-setrow__control > .ui-seg > .ui-seg__opt) { flex: 1 1 0; }
.settings-search { margin-bottom: var(--s-3); }
.settings-search > svg { flex-shrink: 0; color: var(--l-ink-3); }
.settings-search input::-webkit-search-cancel-button { display: none; }
/* 上下内边距按 36 高和一行字算：导航项正好 36，和上面的搜索框一样高（规范 2.1，审计第三轮 T4） / The block padding comes from the 36 height and one line, so an item is exactly 36 like the search box (spec 2.1, audit round 3, T4) */
.settings-nav__item { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 0 var(--s-2); min-height: var(--h-md); padding: calc((var(--h-md) - 1lh) / 2) var(--s-3); border: 0; border-radius: var(--r-2); background: transparent; color: var(--l-ink-2); font: inherit; font-size: var(--t-3); text-align: left; cursor: pointer; }
@media (hover: hover) { .settings-nav__item:hover { background: var(--l-canvas); color: var(--l-ink); } }
/* 列表在卡片里贴着边，外面的焦点框会被卡片裁掉，框画在这一项里面 / The list sits flush in its card, which clips an outer focus ring, so the ring is drawn inside the item */
.settings-nav__item:focus-visible { outline-offset: -3px; }
/* 选中只换底色和颜色，不改字重（规范 1.6，审计 T12） / Selection changes fill and colour, never weight (spec 1.6, audit T12) */
.settings-nav__item[aria-current="true"] { background: var(--l-sunk); color: var(--l-ink); }
.settings-nav__summary, .settings-nav__chevron { display: none; }
/* 改过的设置：名字后面一个墨点，和工作台的一样（规范 8.1，审计第三轮 T8） / A changed setting: an ink dot after its name, as on the workbench (spec 8.1, audit round 3, T8) */
.settings-dot { margin-inline-start: var(--s-2); vertical-align: .1em; }
/* 下边 16 加最后一行自己的 8 是 24，和左右一样（规范 6.4，审计第二轮 T2） / 16 plus the last row's own 8 makes 24, the side inset (spec 6.4, audit round 2, T2) */
.settings-pane { min-width: 0; padding: var(--s-5); border-left: 1px solid var(--l-hair); }
.settings-back { display: none; }
.settings-group + .settings-group { margin-top: var(--s-6); }
.settings-group__head { margin: 0 0 var(--s-2); }
.settings-group__head--actions { display: flex; flex-wrap: wrap; align-items: flex-start; justify-content: space-between; gap: var(--s-3); }
.settings-group__head h2 { margin: 0; color: var(--l-ink); font-size: var(--t-3); font-weight: var(--w-bold); }
.settings-group__head--lead { margin-bottom: var(--s-4); }
.settings-group__head--lead h2 { font-size: var(--t-4); }
/* 组标题下一句说明：这一组管什么 / One line under the group title saying what the group covers */
.settings-group__desc { margin: 2px 0 0; color: var(--l-ink-3); font-size: var(--t-2); }
/* 导航在旁边时，窗格的第一个标题和导航的搜索框在同一条中线上；下面少留 4，第一个字段还和第一个导航项齐平（审计第七轮 T3）
   With the nav alongside, the pane's first title shares the nav search box's centre line; 4 less below keeps the first field level with the first nav item (audit round 7, T3) */
@media (min-width: 861px) {
  /* 每个标题下面都是 16：少的那 4 从导航的搜索框下面拿，第一个导航项和第一个字段还是齐平（审计第八轮 T2）
     16 under every heading: the 4 comes from under the nav search box instead, so the first nav item and the first field stay level (audit round 8, T2) */
  .settings-search { margin-bottom: var(--s-4); }
  .settings-pane > :first-child .settings-group__head--lead h2 { padding-top: calc((var(--h-md) - 1lh) / 2); }
}
/* 设置行之间一条细线，和编辑页「其他」卡片同一种行 / A hairline between setting rows, the same row as the editor's 其他 card */
.settings-rows { display: grid; gap: 0; }
.settings-rows > .ui-setrow + .ui-setrow { border-top: 1px solid var(--l-hair); }
/* 开关上下各补 6 凑成 36 的格子，只为行和行之间一样高；最后一行下面不补，卡片底边离它和离一个输入框一样远（审计第四轮 T1）
   The 6 above and below a switch makes the 36 slot only for the pitch between rows; not under the last row, so the card's bottom sits as far from it as from a field (audit round 4, T1) */
.settings-rows > .ui-setrow--toggle:last-child :deep(.ui-switch) { margin-bottom: 0; }
.settings-list { min-width: 0; display: grid; gap: var(--s-2); }
.settings-list__row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--s-1); }
.settings-list__add { justify-self: start; }
.settings-empty { display: grid; justify-items: center; gap: var(--s-2); padding: var(--s-7) var(--s-4); text-align: center; }
.settings-empty strong { color: var(--l-ink); font-size: var(--t-3); }
.settings-empty p { margin: 0; color: var(--l-ink-3); font-size: var(--t-2); }
.settings-row__key { color: var(--l-ink-3); font-family: var(--mono); font-size: var(--t-1); overflow-wrap: anywhere; }
/* 12 号的等宽 key 字身矮、行框高，看起来在名字和框的正中间：只把画出来的字往上提 2，和名字下的说明一样离名字近（审计第八轮 T3）
   The 12px mono key has short glyphs in a tall line box and looked centred between its name and the box: only the drawn text rises 2, as
   near its name as a note (audit round 8, T3) */
.settings-row__key { position: relative; top: calc(var(--s-1) / -2); }
/* 框和出错的说法上下排，间距和「其余请求」那一行一样（config-v2.css sets__stack） / The box and its error stack, spaced as on the 其余请求 row
   (sets__stack in config-v2.css) */
.settings-control { display: grid; gap: var(--s-2); }
@media (max-width: 860px) {
  /* 手机：先是分组列表（像系统设置），点进一组再看它的设置，搜索时直接看结果。
     A phone: the group list first, like system settings; a tap opens one group; searching shows results directly. */
  .settings { display: block; min-height: 0; }
  /* 搜索框和结果同一条左右边线：导航的左右内边距和窗格一样 16（审计 T11）；上边也是 16，四边一样（审计第三轮 T7）
     The search box shares the results' edges: the nav's inline padding matches the pane's 16 (audit T11); 16 at the top too, the same on every side (audit round 3, T7) */
  .settings-nav { position: static; padding: var(--s-4) var(--s-4) var(--s-3); }
  .settings-nav__item { min-height: var(--h-touch); grid-template-columns: minmax(0, 1fr) auto; grid-template-rows: auto auto; }
  .settings-nav__summary { display: block; grid-column: 1; color: var(--l-ink-3); font-size: var(--t-1); font-weight: var(--w-normal); overflow-wrap: anywhere; }
  .settings-nav__chevron { display: block; grid-column: 2; grid-row: 1 / 3; margin-right: -6px; color: var(--l-ink-3); }
  .settings-nav__item[aria-current="true"] { background: transparent; }
  /* 手机上是一张目录：每一项都是墨色标题，没有哪一项是「选中」 / On phones the list is a contents page: every title is ink, none is "selected" */
  .settings-nav__item, .settings-nav__item[aria-current="true"] { color: var(--l-ink); }
  /* 分组列表的字和搜索框左边对齐，行与行之间一条细线，和其他手机列表一样 / Group rows line up with the search box's left edge, with a hairline between rows like every other phone list */
  /* 分组列表的分隔线贴到卡片两边，搜索框仍然左右各 16 / The group list's dividers reach the card edges; the search box keeps 16 on each side */
  .settings-nav { gap: 0; padding-inline: 0; padding-bottom: var(--s-1); }
  /* 搜索框下面直接是第一项，距离和项与项之间的细线到字一样 / The first item follows the search directly, as far below it as text sits below each hairline */
  .settings-search { margin-inline: var(--s-4); margin-bottom: var(--s-1); }
  .settings-nav__item { padding-inline: var(--s-4); border-radius: 0; font-weight: var(--w-medium); }
  .settings-nav__item + .settings-nav__item { border-top: 1px solid var(--l-hair); }
  /* 行是直角的，焦点框照样圆角，和别的焦点框一样 / The rows are square, but the focus ring stays rounded like every other ring */
  .settings-nav__item:focus-visible { border-radius: var(--r-2); }
  .settings-nav__summary { font-size: var(--t-2); }
  /* 下边 8 加最后一行自己的 8 是 16，和左右一样（规范 6.4，审计第二轮 T2） / 8 plus the last row's own 8 makes 16, the side inset (spec 6.4, audit round 2, T2) */
  .settings-pane { display: none; padding: var(--s-4) var(--s-4) var(--s-2); border-left: 0; }
  /* 搜索时结果紧跟在搜索框下面：框下 12 加导航下边 12，第一组标题离框 24（审计第三轮 T7） / Search results follow the box: 12 under it plus the nav's 12 puts the first heading 24 below (audit round 3, T7) */
  /* 搜索结果的第一个标题离搜索框和后面的标题离上一组一样远：它是结果的开头，不是搜索框的说明（规范 6.2，审计第七轮 T1）
     The first result heading sits as far below the search box as later headings sit below the group before: it starts the results, it does not caption the box (spec 6.2, audit round 7, T1) */
  .settings--searching .settings-pane { padding-top: var(--s-4); }
  .settings--open .settings-nav > :not(.settings-search) { display: none; }
  /* 打开一组时手机上只留「全部设置」返回，搜索框在分组列表里 / An open group keeps only the back link; search lives with the group list */
  .settings--open:not(.settings--searching) .settings-nav { display: none; }
  .settings--open .settings-pane { display: block; }
  /* 「全部设置」往上收：按钮看不见的留白不算，字离卡片上边 16，和列表里搜索框的上边一样（审计第三轮 T7）
     全部设置 is pulled up: the button's invisible padding does not count, so its text sits 16 under the card edge like the search box in the list (audit round 3, T7) */
  .settings-back { display: inline-flex; margin: calc((1lh - var(--h-md)) / 2) 0 var(--s-2) calc(var(--s-2) * -1); }
}
@media (max-width: 640px) {
  .settings-back { margin-top: calc((1lh - var(--h-md)) / 2); }
  /* 只有名字一行的开关放在最后一行时，44 高的行比开关多出 2：收回来，卡片底边离它和离一个输入框一样远（审计第五轮 T1）
     A single-line switch row that ends the pane is 2 taller than its switch in the 44 row: taken back, so the card's bottom sits as far from it as from a field (audit round 5, T1) */
  .settings-rows > .ui-setrow--toggle:last-child:not(:has(.ui-setrow__label > :nth-child(2))) { margin-bottom: calc((var(--switch-h) + var(--s-2) * 2 - var(--h-touch)) / 2); }
}
@container setrows (max-width: 38rem) {
  .settings-rows > .ui-setrow--toggle:last-child:not(:has(.ui-setrow__label > :nth-child(2))) { margin-bottom: calc((var(--switch-h) + var(--s-2) * 2 - var(--h-touch)) / 2); }
}
</style>
