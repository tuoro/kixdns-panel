<script setup lang="ts">
import { ChevronDown, ChevronRight, Plus, Trash2, X } from '@lucide/vue'
import UiHelp from '../components/ui/UiHelp.vue'
import UiLeave from '../components/ui/UiLeave.vue'
import UiList from '../components/ui/UiList.vue'
import { computed, nextTick, ref, useId } from 'vue'
import UiMenu from '../components/ui/UiMenu.vue'
import UiSelect from '../components/ui/UiSelect.vue'
import UiTabs from '../components/ui/UiTabs.vue'
import { newOf, opPart, SUGGEST, type AnyCond } from '../config-model/condKinds'
import { bangNote, geositeWarning, uncheckedNote } from '../config-model/geosite'
import { exactWildcardProblem, opOf, valueProblem, withoutWildcard, type FieldDef } from '../config-model/model'
import ChipsInput from './ChipsInput.vue'
import GeositeInput from './GeositeInput.vue'
import { usePhone } from './phone'
import PhoneSheet from './PhoneSheet.vue'
import { newId } from './store'
import { useGeositeCatalog } from './useGeosite'

// 条件表单：一个条件一行，从左往右读成一句话——「域名　[不是 ▾]　[beta.apple.com]　×」，和邮件规则、防火墙规则一个写法。
// 有两项以上才出现顶上那句「满足以下 [全部 ▾] 条件……」；只有一项时没有可选的，不摆出来。
// 「添加条件」只列字段，每次都新加一行（同一字段可以有几行：是 apple.com、不是 beta.apple.com）；最底下是「条件组」，
// 要混着用「全部」和「任一」时才用到：一块浅底，组里的行和外面的行对在同几条竖线上，只有一层。
// The condition form: one condition per row, read left to right as a sentence — 「域名 [不是 ▾] [beta.apple.com] ×」, the way
// mail rules and firewall rules are written. The 「满足以下 [all ▾] 条件」 sentence appears only with two or more items. 添加条件
// lists fields only and always adds a new row (one field may have several: is apple.com, is not beta.apple.com); 条件组 at the
// bottom is for mixing all and any: a lightly shaded block whose rows line up with the outer rows, one level deep.
type Match = 'all' | 'any'
interface AnyGroup { id: number; group: true; match: Match; items: AnyCond[] }
type AnyItem = AnyCond | AnyGroup
interface AnyTree { match: Match; items: AnyItem[] }

const props = withDefaults(defineProps<{
  modelValue: AnyTree
  fields: Record<string, FieldDef>
  // 「添加条件」菜单里字段的顺序 / The order of fields in the 添加条件 menu
  order: string[]
  groups?: boolean
  nested?: boolean
  // 顶上那句话的前后两半，中间是「全部 / 任一」 / The two halves of the top sentence around 全部 / 任一
  lead?: [string, string]
  empty?: string
  showErrors?: boolean
}>(), { groups: true, nested: false, lead: () => ['满足以下', '条件时用这条规则'], empty: '没有条件，所有请求都会用这条规则。', showErrors: false })
const emit = defineEmits<{ 'update:modelValue': [value: AnyTree] }>()
// 错误提示的 id：读屏器读完输入框接着读它 / Error message ids, read after the field by screen readers
const uid = useId()
const errId = (i: number): string => `${uid}-err-${i}`
const MATCHES = [{ value: 'all', label: '全部' }, { value: 'any', label: '任一' }]
const GROUP = '__group'
const phone = usePhone()
const root = ref<HTMLElement | null>(null)
const editing = ref<number | null>(null)
const isGroup = (item: AnyItem): item is AnyGroup => 'group' in item
const menu = computed(() => [
  ...props.order.map((f) => ({ value: f, label: props.fields[f]!.label })),
  ...(props.groups && !props.nested ? [{ value: GROUP, label: '条件组（混用全部和任一）' }] : []),
])
const editingCond = computed(() => {
  const item = editing.value === null ? null : props.modelValue.items[editing.value]
  return item && !isGroup(item) ? item : null
})

const def = (c: AnyCond) => props.fields[c.field]!
const op = (c: AnyCond) => opOf(def(c), c)
const ops = (c: AnyCond) => def(c).ops.map((o) => ({ value: o.value, label: o.label }))
// 手机行的第二行：比较在前、值在后（「不是 beta.apple.com」），和桌面那一行读法一样 / The phone row's second line: comparison then values (「不是 beta.apple.com」), read the same as the desktop row
// 手机行的名字已经是字段名，第二行只写选项本身（「属于 cn」「是内网」），不用带主语的那句 / The phone row's name is the field already, so its second line says just the option (「属于 cn」, 「是内网」), not the sentence with a subject
const opWord = (c: AnyCond) => op(c).label
const valid = (c: AnyCond) => (v: string) => !def(c).valid || def(c).valid!(v, c)
const problem = (c: AnyCond) => (props.showErrors ? valueProblem(def(c), c) : null)
// GeoSite 条件：写了数据里没有的值随时提醒（不等到保存），写了 @! 时说明它在这里的意思
// GeoSite conditions: a value the data lacks is flagged at once (not only on save), and @! is explained when written
const catalog = useGeositeCatalog()
const isGeo = (c: AnyCond): boolean => c.field === 'geosite' || c.field === 'request_geosite'
const geoWarn = (c: AnyCond) => (isGeo(c) ? geositeWarning(c.values, c.negate, catalog.value) : null)
const geoNote = (c: AnyCond) => (isGeo(c) ? bangNote(c.values) : null)
// 有文件读不到时「分类不存在」的提醒停了，说一句为什么 / With a file unread the missing-category warning is off, so say why
const geoUnchecked = (c: AnyCond) => (isGeo(c) ? uncheckedNote(catalog.value) : null)
const setItems = (items: AnyItem[]) => emit('update:modelValue', { ...props.modelValue, items })
const setMatch = (match: string) => emit('update:modelValue', { ...props.modelValue, match: match as Match })
function patch(i: number, part: Partial<AnyCond>): void {
  setItems(props.modelValue.items.map((c, j) => (j === i && !isGroup(c) ? { ...c, ...part } : c)))
}
// 域名「属于」本身就含子域名：写进来的 *. 去掉，框下面说一句为什么。「就是」不收 *.，标红
// 域名 属于 covers subdomains already: a *. written in is dropped, with a line under the field saying why. 就是 refuses *. and marks it red
const isDomainField = (c: AnyCond) => c.field === 'domain' || c.field === 'request_domain'
const coversSubdomains = (c: AnyCond) => isDomainField(c) && !c.regex && !c.exact
const wildcardDropped = ref(new Set<number>())
const wildcardNote = (c: AnyCond) => (coversSubdomains(c) && wildcardDropped.value.has(c.id) ? '「属于」已经包含子域名，*. 不用写' : null)
// 「就是」配 *. 当场说清楚，不等保存 / 就是 with *. is explained at once, not only on save
const wildcardConflict = (c: AnyCond) => (isDomainField(c) ? exactWildcardProblem(c) : null)
// 提示只说刚才那一下：下一次改这个条件时就收起 / The note speaks of that one edit only: the next change to the condition takes it away
function withSubdomainsCovered(c: AnyCond, part: Partial<AnyCond>): Partial<AnyCond> {
  const next = { ...c, ...part }
  const dropped = new Set(wildcardDropped.value)
  const strip = coversSubdomains(next) && next.values.some((v) => v.startsWith('*.'))
  if (strip) dropped.add(c.id)
  else dropped.delete(c.id)
  wildcardDropped.value = dropped
  return strip ? { ...part, values: [...new Set(next.values.map(withoutWildcard))] } : part
}
function setValues(i: number, values: string[]): void {
  const item = props.modelValue.items[i]
  if (item && !isGroup(item)) patch(i, withSubdomainsCovered(item, { values }))
}
function setOp(i: number, value: string): void {
  const item = props.modelValue.items[i]
  if (!item || isGroup(item)) return
  const next = def(item).ops.find((o) => o.value === value)
  if (next) patch(i, withSubdomainsCovered(item, opPart(next)))
}
// 手机编辑页底下那句：域名先说范围，再说填几个怎么算 / The line under the phone editor: for domains the reach first, then how several values count
function sheetHelp(c: AnyCond): string {
  const count = c.negate ? '可以填几个，全都不符合才算' : '可以填几个，符合其中一个就算'
  // 红字已经说了「就是」管多大，这里不再重复 / The red line already says what 就是 covers, so it is not repeated here
  if (!isDomainField(c) || c.regex || wildcardConflict(c)) return count
  // 刚去掉过 *. 时用那句说明代替范围，不把子域名说两遍 / Right after a *. was dropped its note stands in for the reach, so subdomains are not said twice
  return `${c.exact ? '只算这个名字本身，不含子域名' : (wildcardNote(c) ?? '包括它下面的所有子域名')}。${count}`
}
function patchGroup(i: number, tree: AnyTree): void {
  setItems(props.modelValue.items.map((c, j) => (j === i && isGroup(c) ? { ...c, match: tree.match, items: tree.items.filter((x): x is AnyCond => !isGroup(x)) } : c)))
}
function remove(i: number): void {
  editing.value = null
  setItems(props.modelValue.items.filter((_, j) => j !== i))
}
async function focusRow(i: number): Promise<void> {
  if (phone.value) {
    editing.value = i
    await nextTick()
    document.querySelector<HTMLInputElement>('.psheet .chips input')?.focus()
    return
  }
  await nextTick()
  const row = root.value?.querySelectorAll<HTMLElement>(':scope > .cform__row')
  const index = props.modelValue.items.slice(0, i + 1).filter((x) => !isGroup(x)).length - 1
  row?.[index]?.querySelector<HTMLInputElement>('input')?.focus()
}
async function add(value: string): Promise<void> {
  if (value === GROUP) { addGroup(); return }
  const items = [...props.modelValue.items, newOf(value, newId(), props.fields)]
  setItems(items)
  await focusRow(items.length - 1)
}
// 新的条件组默认和外面相反：外面「全部」，组里「任一」，这正是要加组的原因 / A new group defaults to the opposite of the outside: all outside, any inside, which is why one adds a group
function addGroup(): void {
  setItems([...props.modelValue.items, { id: newId(), group: true, match: props.modelValue.match === 'all' ? 'any' : 'all', items: [] }])
}
</script>

<template>
  <div ref="root" class="cform" :class="{ 'cform--nested': nested, 'cform--phone': phone }">
    <p v-if="!nested && modelValue.items.length > 1" class="cform__match"><span>{{ lead[0] }}</span><UiSelect :model-value="modelValue.match" :options="MATCHES" label="满足全部还是任一条件" size="sm" @update:model-value="setMatch" /><span>{{ lead[1] }}</span></p>
    <p v-if="!modelValue.items.length && (nested || empty)" class="cform__empty">{{ nested ? '这一组还没有条件。' : empty }}</p>
    <UiList>
      <template v-for="(item, i) in modelValue.items" :key="item.id">
        <div v-if="isGroup(item)" class="cform__group">
          <div class="cform__ghead"><span>这一组满足</span><UiSelect :model-value="item.match" :options="MATCHES" label="这一组满足全部还是任一条件" size="sm" @update:model-value="patchGroup(i, { match: $event as Match, items: item.items })" /><span>条件</span><button class="ui-icon-btn ui-icon-btn--sm cform__x cform__gx" type="button" aria-label="去掉这一组" title="去掉这一组" @click="remove(i)"><X :size="16" /></button></div>
          <CondForm nested :model-value="{ match: item.match, items: item.items }" :fields="fields" :order="order" :groups="false" :show-errors="showErrors" @update:model-value="patchGroup(i, $event)" />
        </div>
        <div v-else-if="!phone" class="cform__row">
          <span class="cform__label">{{ def(item).label }}<UiHelp v-if="item.field === 'geosite' || item.field === 'request_geosite'" topic="geosite" /></span>
          <UiSelect v-if="def(item).ops.length > 1" class="cform__op" :model-value="op(item).value" :options="ops(item)" :label="`${def(item).label}怎么比`" @update:model-value="setOp(i, $event)" />
          <span v-else class="cform__label cform__op">{{ op(item).label }}</span>
          <div v-if="def(item).values" class="cform__ctl">
            <GeositeInput v-if="isGeo(item)" :model-value="item.values" :describedby="problem(item) ? errId(i) : undefined" :label="def(item).label" :placeholder="def(item).placeholder" :valid="valid(item)" :invalid="Boolean(problem(item))" @update:model-value="patch(i, { values: $event })">
              <p v-if="problem(item)" :id="errId(i)" class="ui-field-error">{{ problem(item) }}</p>
              <p v-else-if="geoWarn(item)" class="ui-field-warn">{{ geoWarn(item) }}</p>
              <p v-if="geoNote(item)" class="ui-field-note">{{ geoNote(item) }}</p>
              <p v-if="geoUnchecked(item)" class="ui-field-note">{{ geoUnchecked(item) }}</p>
            </GeositeInput>
            <template v-else>
              <ChipsInput :model-value="item.values" :describedby="problem(item) ? errId(i) : undefined" :label="def(item).label" :placeholder="def(item).placeholder" :suggestions="SUGGEST[item.field] ?? []" :upper="def(item).upper" :spaces="item.field === 'txt'" :valid="valid(item)" :invalid="Boolean(problem(item))" @update:model-value="setValues(i, $event)" />
              <p v-if="problem(item)" :id="errId(i)" class="ui-field-error">{{ problem(item) }}</p>
              <p v-else-if="wildcardConflict(item)" class="ui-field-error">{{ wildcardConflict(item) }}</p>
              <p v-else-if="wildcardNote(item)" class="ui-field-note">{{ wildcardNote(item) }}</p>
            </template>
          </div>
          <span v-else />
          <button class="ui-icon-btn ui-icon-btn--sm cform__x" type="button" :aria-label="`去掉「${def(item).label}」`" :title="`去掉「${def(item).label}」`" @click="remove(i)"><X :size="16" /></button>
        </div>
        <button v-else class="cform__row cform__prow" :class="{ 'is-bad': Boolean(problem(item)) }" type="button" @click="editing = i">
          <span><b>{{ def(item).label }}</b><span class="cform__sum"><span v-if="def(item).values && !item.values.length" class="is-empty">还没填值</span><template v-else>{{ opWord(item) }}<template v-if="def(item).values">{{ ' ' }}<span>{{ item.values.join('、') }}</span></template></template></span><span v-if="!problem(item) && geoWarn(item)" class="cform__pwarn">{{ geoWarn(item) }}</span></span>
          <ChevronRight :size="16" aria-hidden="true" />
        </button>
      </template>
    </UiList>
    <UiMenu :items="nested ? menu.filter((m) => m.value !== GROUP) : menu" label="添加条件" align="start" :trigger-class="phone ? 'cform__padd' : 'ui-btn ui-btn--text ui-btn--sm ui-btn--inline cform__add'" @select="add"><Plus :size="14" aria-hidden="true" />添加条件<ChevronDown v-if="!phone" :size="14" aria-hidden="true" /></UiMenu>
  </div>
  <UiLeave>
    <PhoneSheet v-if="phone && editingCond" :title="def(editingCond).label" @close="editing = null">
      <UiTabs v-if="!def(editingCond).values || def(editingCond).ops.length === 2" :model-value="op(editingCond).value" :items="ops(editingCond)" :label="`${def(editingCond).label}怎么比`" variant="segment" @update:model-value="setOp(editing!, $event)" />
      <UiSelect v-else :model-value="op(editingCond).value" :options="ops(editingCond)" :label="`${def(editingCond).label}怎么比`" @update:model-value="setOp(editing!, $event)" />
      <template v-if="def(editingCond).values">
        <GeositeInput v-if="isGeo(editingCond)" :model-value="editingCond.values" :label="def(editingCond).label" :placeholder="def(editingCond).placeholder" :valid="valid(editingCond)" :invalid="Boolean(problem(editingCond))" @update:model-value="patch(editing!, { values: $event })">
          <p v-if="geoWarn(editingCond)" class="ui-field-warn">{{ geoWarn(editingCond) }}</p>
          <p v-if="geoNote(editingCond)" class="ui-field-note">{{ geoNote(editingCond) }}</p>
          <p v-if="geoUnchecked(editingCond)" class="ui-field-note">{{ geoUnchecked(editingCond) }}</p>
        </GeositeInput>
        <ChipsInput v-else :model-value="editingCond.values" :label="def(editingCond).label" :placeholder="def(editingCond).placeholder" :suggestions="SUGGEST[editingCond.field] ?? []" :upper="def(editingCond).upper" :spaces="editingCond.field === 'txt'" :valid="valid(editingCond)" :invalid="Boolean(problem(editingCond))" @update:model-value="setValues(editing!, $event)" />
        <p v-if="wildcardConflict(editingCond)" class="ui-field-error">{{ wildcardConflict(editingCond) }}</p>
        <p class="cform__help">{{ sheetHelp(editingCond) }}</p>
      </template>
      <template #foot><button class="ui-btn ui-btn--text psheet__delete" type="button" @click="remove(editing!)"><Trash2 :size="16" aria-hidden="true" />删除</button></template>
    </PhoneSheet>
  </UiLeave>
</template>
