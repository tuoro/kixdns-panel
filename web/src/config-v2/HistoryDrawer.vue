<script setup lang="ts">
import { useReturnFocus } from '../composables/useReturnFocus'
import { Ellipsis, Trash2, X } from '@lucide/vue'
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import type { ConfigVersion } from '../api/types'
import UiList from '../components/ui/UiList.vue'
import UiMenu from '../components/ui/UiMenu.vue'
import { useConfirm } from '../composables/useConfirm'
import { useConnection } from '../composables/useConnection'
import { useSession } from '../composables/useSession'
import { useToast } from '../composables/useToast'
import { diffModels, differences, type DiffBlock } from '../config-model/diff'
import DiffBlocks from './DiffBlocks.vue'
import { readConfig } from '../config-model/document'
import { actorName, errorMessage, formatVersionTime } from '../utils'
import RuleText from './RuleText.vue'
import { appliedModel, unsaved } from './store'
import { bulkDeleting, currentVersionId, deferSave, deleteVersion, saveInFlight, whenSettledOrLocked, refuseWhileLocked, deleteVersions, deleting, failureCause, friendlyRuntimeError, pendingAfter, restoreVersion, sayNotTaken, restoring, versionDetail, versions } from './useConfigDocument'
// 关上后焦点回到打开它的控件 / Focus returns to the opener on close
useReturnFocus()

// 历史版本：一行是备注加「#编号 · 时间」，点一行看「恢复它会改什么」；恢复和删除在行的菜单里，「选择」可以一次删几个。
// History: a row is the note plus 「#id · time」; clicking it shows what restoring would change. Restore and delete live in the row's
// menu, and 选择 deletes several at once.
const props = defineProps<{ compareWith?: number | null }>()
const emit = defineEmits<{ close: []; rule: [id: number] }>()
const toast = useToast()
const confirm = useConfirm()
const dialog = ref<HTMLDialogElement | null>(null)
const diffDialog = ref<HTMLDialogElement | null>(null)
const selecting = ref(false)
const picked = ref<number[]>([])
const preview = ref<ConfigVersion | null>(null)
// 比较的结果：打开一行后去取那个版本的全文，拿到才算；没拿到之前是 null，什么都不显示
// The comparison: a row's full content is fetched when opened and compared once it arrives; null until then, and nothing shows
const blocks = ref<DiffBlock[] | null>(null)
// 版本内容 0.3 秒还没到：比较里先写一句正在读取，不留一块空白 / The version's content not back after 0.3 s: the compare sheet says it is reading instead of showing a blank
const slowDiff = ref(false)
let slowTimer: ReturnType<typeof setTimeout> | undefined
onBeforeUnmount(() => clearTimeout(slowTimer))
// 有哪个版本正在恢复或删除时，菜单里的操作都停一停 / While any version is being restored or deleted the menu actions wait
// 配置页正在保存时也算忙：恢复会和那次保存撞上，变成「别处改过了」 / A save running on the config page counts as busy too: a restore would collide with it and read as 别处改过了
// 回应丢了的那次写入还没核对时按钮照常在，按了说一句为什么不做（见 restore、remove），和「查看修改」里的保存一样 / While a lost write is
// unchecked the buttons stay and a press says why nothing happens (see restore, remove), as the save in 查看修改 does
const busy = computed(() => restoring.value !== null || deleting.value !== null || bulkDeleting.value || saveInFlight.value)

const isCurrent = (v: ConfigVersion) => v.id === currentVersionId.value
const deletable = computed(() => versions.value.filter((v) => !isCurrent(v)))
onMounted(async () => {
  dialog.value?.showModal()
  if (props.compareWith) { const v = versions.value.find((x) => x.id === props.compareWith); if (v) await openDiff(v) }
})

// 比较方向固定：现在生效的 → 这个版本（恢复它会发生什么） / Fixed direction: the applied one → this version (what restoring it does)
async function openDiff(v: ConfigVersion): Promise<void> {
  if (selecting.value || isCurrent(v)) return
  preview.value = v
  blocks.value = null
  slowDiff.value = false
  clearTimeout(slowTimer)
  slowTimer = setTimeout(() => { slowDiff.value = blocks.value === null }, 300)
  await nextTick()
  diffDialog.value?.showModal()
  try {
    const detail = await versionDetail(v.id)
    // 等的时候关掉了或换了一个版本，这份就不要了 / Closed or switched to another version meanwhile: this one is dropped
    if (preview.value?.id !== v.id) return
    blocks.value = diffModels(appliedModel.value, readConfig(detail.content).model, 'restore')
  } catch (error) {
    toast.error(errorMessage(error))
    if (preview.value?.id === v.id) closeDiff()
  }
}
function closeDiff(): void { diffDialog.value?.close(); preview.value = null; blocks.value = null }
async function restore(v: ConfigVersion): Promise<void> {
  if (refuseWhileLocked(`恢复版本 #${v.id}`)) return
  const ok = await confirm.ask({
    title: `恢复为版本 #${v.id}`,
    // KixDNS 停着或连不上时恢复出来的新版本先存成待应用，和恢复后的提示说的一样 / With KixDNS stopped or unreachable the restored version is stored as pending, as the toast after it says
    body: `${unsaved.value ? '没保存的修改会丢失。' : ''}会用版本 #${v.id} 的内容生成一个新版本，${deferSave.value ? `${pendingAfter()}` : '并立即应用'}；现在这一版留在历史里，随时可以再恢复。`,
    confirmLabel: `恢复为版本 #${v.id}`,
    // 会丢掉草稿时按会丢东西处理：焦点放在取消上 / When it drops the draft it is treated as losing something: focus starts on cancel
    destructive: unsaved.value,
  })
  if (!ok) return
  closeDiff()
  // 确认框开着的时候配置页开始了保存（立即更新下好以后直接存）：等它做完、读回新的那份再恢复，不和它撞成「别处改过了」
  // A save began on the config page while the confirm was open (立即更新 saving as it lands): the restore waits for it and its re-read, rather than collide
  // with it as 别处改过了
  // 那次保存的回应丢了、页面锁住：不恢复，说一句（不等核对，那时人可能已经走了） / That save lost its answer and the page locked: no restore, and a
  // line says why (no waiting for the check, by which time the user may have left)
  await whenSettledOrLocked()
  if (refuseWhileLocked(`恢复版本 #${v.id}`)) return
  // 恢复途中退出登录或会话过期：结果不再报（和保存途中退出一样），登录页上不冒出配置页的提示
  // Signed out or expired mid-restore: the outcome is not reported (as with a save), so no config-page toast appears on the login page
  const session = useSession()
  try {
    const r = await restoreVersion(v.id)
    // 被拒：那一版已经存下、没有生效，原因由提示条说 / Refused: that version is stored and did not take, and the notice gives the cause
    if (!session.authenticated.value) return
    if (r.state === 'failed') sayNotTaken(`版本\u00a0#${v.id}\u00a0的内容\u200b存成了版本\u00a0#${r.versionId}，没有生效`)
    else toast.success(r.state === 'pending' ? `版本\u00a0#${v.id}\u00a0的内容\u200b存成了待应用版本\u00a0#${r.versionId}，${pendingAfter()}` : `已恢复为版本 #${v.id} 的内容，当前版本\u00a0#${r.versionId}`)
  } catch (error) {
    // 原因照「没有生效」那几处的说法（校验没过说成「没有通过 KixDNS 的校验」） / The cause as the 没有生效 messages put it (a failed
    // check reads 没有通过 KixDNS 的校验)
    if (session.authenticated.value) toast.error(`没有恢复版本 #${v.id}：${failureCause(friendlyRuntimeError(error))}`)
  }
}
async function remove(v: ConfigVersion): Promise<void> {
  if (isCurrent(v)) { toast.error('正在用的版本不能删除：先恢复别的版本'); return }
  if (refuseWhileLocked(`删除版本 #${v.id}`)) return
  const ok = await confirm.ask({ title: `删除配置版本 #${v.id}`, body: '删除后找不回来。当前生效的配置不受影响。', confirmLabel: '删除这个版本', items: [`#${v.id} · ${v.message || '未填写备注'}`], destructive: true })
  if (!ok) return
  // 和恢复一样，等配置页正在做的保存做完，页面锁住就不删 / As with a restore, wait for a save under way on the config page, and delete
  // nothing once the page locks
  await whenSettledOrLocked()
  if (refuseWhileLocked(`删除版本 #${v.id}`)) return
  try {
    await deleteVersion(v)
    // 那一行淡出、收起就是回应；一次删好几个时它们直接没了，那时才弹提示说删了几个 / The row fading and closing is the answer; several
    // deleted at once simply go, and only then does a toast say how many
    toast.say(`配置版本 #${v.id} 已删除`)
  } catch (error) {
    // 和恢复一样先说没做成什么 / As with restore, first say what did not happen
    toast.error(`没有删除版本 #${v.id}：${friendlyRuntimeError(error)}`)
  }
}
async function removePicked(): Promise<void> {
  const list = versions.value.filter((v) => picked.value.includes(v.id))
  if (refuseWhileLocked('删除所选版本')) return
  const ok = await confirm.ask({ title: `删除 ${list.length} 个历史版本`, body: '删除后找不回来。当前生效的配置不受影响。', confirmLabel: `删除 ${list.length} 个版本`, items: list.map((v) => `#${v.id} · ${v.message || '未填写备注'}`), destructive: true })
  if (!ok) return
  await whenSettledOrLocked()
  if (refuseWhileLocked('删除所选版本')) return
  try {
    const count = await deleteVersions(list.map((v) => v.id))
    toast.success(`已删除 ${count} 个配置版本`)
    picked.value = []
    selecting.value = false
  } catch (error) {
    toast.error(`没有删除所选版本：${friendlyRuntimeError(error)}`)
  }
}
function toggle(v: ConfigVersion): void {
  if (isCurrent(v)) return
  picked.value = picked.value.includes(v.id) ? picked.value.filter((x) => x !== v.id) : [...picked.value, v.id]
}
// 连不上面板时比较、恢复、删除都要问面板，按了只会失败：先停用，横幅说为什么 / With the panel unreachable compare, restore and delete all need the panel and could only fail: disabled, the banner says why
const { down: panelDown } = useConnection()
const menu = () => [
  { value: 'compare', label: '和当前比较', disabled: panelDown.value },
  { value: 'restore', label: '恢复为这个版本', disabled: busy.value || panelDown.value },
  { value: 'delete', label: '删除这个版本', danger: true, disabled: busy.value || panelDown.value },
]
function act(v: ConfigVersion, value: string): void {
  if (value === 'compare') void openDiff(v)
  else if (value === 'restore') void restore(v)
  else if (value === 'delete') void remove(v)
}
function onRuleLink(id: number): void { dialog.value?.close(); emit('rule', id) }
</script>

<template>
  <dialog ref="dialog" class="pdrawer hist" aria-labelledby="hist-title" @cancel.prevent="preview ? closeDiff() : emit('close')" @click.self="emit('close')">
    <aside class="pdrawer__panel" :class="{ 'is-covered': preview }">
      <header class="pdrawer__head">
        <h2 id="hist-title">历史版本</h2>
        <button class="ui-icon-btn" type="button" aria-label="关闭历史版本" title="关闭历史版本" @click="emit('close')"><X :size="16" /></button>
      </header>
      <ol v-if="versions.length" class="hist__list">
        <UiList>
          <li v-for="v in versions" :key="v.id" class="hist__row" :class="{ 'is-picked': picked.includes(v.id), 'is-current': isCurrent(v) }">
            <label v-if="selecting" class="ui-checkbox hist__check" :class="{ 'is-hidden': isCurrent(v) }"><input type="checkbox" :checked="picked.includes(v.id)" :disabled="isCurrent(v)" :aria-label="`选择版本 #${v.id}`" @change="toggle(v)"><i></i></label>
            <button class="hist__main" type="button" :disabled="(isCurrent(v) && !selecting) || panelDown" @click="selecting ? toggle(v) : openDiff(v)">
              <span class="hist__note" :class="{ 'is-empty': !v.message }">{{ v.message || '未填写备注' }}</span>
              <span class="hist__meta">#{{ v.id }} · {{ formatVersionTime(v.created_at) }} · {{ actorName(v.actor) }}</span>
            </button>
            <span class="hist__tags">
              <span v-if="restoring === v.id" class="hist__busy"><span class="ui-spin" aria-hidden="true"></span>恢复中</span>
              <span v-else-if="deleting === v.id" class="hist__busy"><span class="ui-spin" aria-hidden="true"></span>删除中</span>
              <span v-else-if="isCurrent(v)" class="ui-tag ui-tag--ok">当前</span>
              <span v-else-if="v.apply_state === 'failed'" class="ui-tag ui-tag--err">失败</span>
              <span v-else-if="v.apply_state === 'pending'" class="ui-tag ui-tag--warn">待应用</span>
            </span>
            <span class="hist__menu"><UiMenu v-if="!isCurrent(v) && !selecting" :items="menu()" :label="`版本 #${v.id} 的操作`" :title="`#${v.id} · ${v.message || '未填写备注'}`" anchor=".hist__row" @select="act(v, $event)" /><!-- 当前版本也占着这一格（不能操作），各行的标签落在同一条右边 / The current version keeps the slot too (disabled), so every row's tag ends on the same right edge --><button v-else-if="isCurrent(v) && !selecting" class="ui-icon-btn ui-icon-btn--sm" type="button" disabled aria-label="当前版本没有可做的操作"><Ellipsis :size="16" aria-hidden="true" /></button></span>
            <p v-if="v.apply_error" class="hist__err"><RuleText :text="failureCause(v.apply_error)" @rule="onRuleLink" /></p>
          </li>
        </UiList>
      </ol>
      <p v-else class="hist__empty">还没有保存过版本</p>
      <!-- 批量删除从底栏进出，页头只有标题和关闭 / Bulk delete is entered and left from the footer; the header holds only the title and close -->
      <footer v-if="selecting" class="pdrawer__foot"><button class="ui-btn ui-btn--secondary" type="button" :disabled="bulkDeleting" @click="selecting = false; picked = []">取消</button><span class="editor__spacer"></span><button class="ui-btn ui-btn--danger" type="button" :disabled="!picked.length || busy || panelDown" @click="removePicked">{{ picked.length ? `删除 ${picked.length} 个版本` : '删除所选' }}</button></footer>
      <footer v-else-if="deletable.length" class="pdrawer__foot hist__foot"><button class="ui-btn ui-btn--danger hist__bulk" type="button" :disabled="panelDown" @click="selecting = true; picked = []"><Trash2 :size="16" aria-hidden="true" />批量删除</button></footer>
    </aside>
    <dialog ref="diffDialog" class="pdialog diffd" aria-labelledby="diff-title" @cancel.prevent="closeDiff" @click.self="closeDiff">
      <div v-if="preview" class="pdialog__panel diffd__panel">
        <header class="pdialog__head">
          <!-- 全文还没到时只有谁、什么时候；比较的那句等算出来再接在前面 / Until the content arrives only who and when; the comparison phrase joins in front once computed -->
          <div class="pdrawer__titles"><h2 id="diff-title">#{{ preview.id }} · {{ preview.message || '未填写备注' }}</h2><p><template v-if="blocks">{{ differences(blocks) ? `和当前比，${differences(blocks)} 处不同` : '和当前一样' }} · </template>{{ actorName(preview.actor) }} · {{ formatVersionTime(preview.created_at) }}</p></div>
          <button class="ui-icon-btn" type="button" aria-label="关闭比较" @click="closeDiff"><X :size="16" /></button>
        </header>
        <div class="pdialog__body diffd__body">
          <template v-if="blocks && blocks.length">
            <p v-if="blocks.some((block) => block.lines.length)" class="diffd__legend">恢复这个版本：<span class="diffd__sign is-del">−</span> 去掉 <span class="diffd__sign is-add">+</span> 加上</p>
            <DiffBlocks :blocks="blocks" />
          </template>
          <p v-else-if="blocks" class="hist__empty">这个版本和当前的配置一样，恢复它不会改变什么。</p>
          <p v-else-if="slowDiff" class="diffd__loading" role="status"><span class="ui-spin" aria-hidden="true"></span>正在读取这个版本</p>
        </div>
        <footer v-if="blocks && blocks.length" class="pdialog__foot"><button class="ui-btn ui-btn--secondary" type="button" @click="closeDiff">关闭</button><button class="ui-btn ui-btn--primary" type="button" :disabled="busy || panelDown" @click="restore(preview)">恢复为版本 #{{ preview.id }}</button></footer>
      </div>
    </dialog>
  </dialog>
</template>
