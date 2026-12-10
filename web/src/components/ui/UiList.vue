<script setup lang="ts">
import { nextTick, ref, watch } from 'vue'

// 列表的增删和换位。不加外层元素，包在 v-for 外面就行，排版一点不变。
// 换位：换了位置的项滑到新位置。竖着排的列表（默认）：新加的一项撑开自己那一行、同时淡入；删掉的一项先淡出，再收起自己那一行。
// 它一直在排版里，所以下面的东西（列表里的、列表外的）都跟着它平滑地让开、补上，不会跳，也不会叠在一起。
// 栅格、横着折行的列表（pin）：删掉的一项钉在原处淡出，后面的等它淡完再滑过去补位；新加的从上面淡进来。
// 换筛选、搜索时列表直接换成结果：stillOn 一变，紧接着那次更新不做动画。拖动时跟着指针的东西（data-instant）也不做。
// A list's additions, removals and moves. It adds no element: wrap it round the v-for and the layout stays as it was. Moved
// items slide to their new place. A vertical list (the default): a new item opens its own row as it fades in; a removed one
// fades first, then closes its row. It stays in the flow throughout, so whatever follows, in the list or after it, moves aside
// and closes up smoothly: nothing jumps and nothing overlaps. A grid or a wrapping row (pin): a removed item is pinned where it
// was and fades, and the rest slide over once it has gone; a new one fades in from above. A change of filter or search swaps
// the list straight to the result: when stillOn changes, the update that follows does not move. Nor does anything that
// follows the pointer in a drag (data-instant).
const props = defineProps<{ stillOn?: unknown; pin?: boolean }>()
// TransitionGroup 第一次更新时就定下换位要不要动、之后不再看换位的类名，所以不换类名：增删直接完成，换位的让它挂上过渡再一下跳到终点
// TransitionGroup settles on its first update whether moves animate and never reads the move class again, so the class stays:
// additions and removals finish at once, and moves are jumped to their end once their transitions are on
const still = ref(false)
watch(() => props.stillOn, () => {
  still.value = true
  void nextTick(() => {
    for (const run of document.getAnimations()) if ((run.effect as KeyframeEffect | null)?.target?.classList.contains('ui-list-move')) run.finish()
    still.value = false
  })
}, { flush: 'sync' })

const quiet = (item: HTMLElement) => still.value || 'instant' in item.dataset || matchMedia('(prefers-reduced-motion: reduce)').matches
const token = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim()
const timing = (duration: string, delay?: string) => ({ duration: parseFloat(token(duration)), delay: delay ? parseFloat(token(delay)) : 0, easing: token('--ease-spring') })

// 一项在排版里占的那一块：高度连同内外边距和边框，在栅格、弹性布局里还有它和前一项之间的间隙；收起时这些都归零
// The space an item takes in the flow: its height with padding, border and margin, and in a grid or flex layout the gap before
// it; closing takes all of it to nothing
function space(item: HTMLElement): [Keyframe, Keyframe] {
  const s = getComputedStyle(item)
  const gap = item.previousElementSibling ? parseFloat(getComputedStyle(item.parentElement!).rowGap) || 0 : 0
  return [
    { height: `${item.offsetHeight}px`, paddingTop: s.paddingTop, paddingBottom: s.paddingBottom, borderTopWidth: s.borderTopWidth, borderBottomWidth: s.borderBottomWidth, marginTop: s.marginTop, marginBottom: s.marginBottom },
    { height: '0px', paddingTop: '0px', paddingBottom: '0px', borderTopWidth: '0px', borderBottomWidth: '0px', marginTop: `${-gap}px`, marginBottom: '0px' },
  ]
}
function hold(item: HTMLElement): void { Object.assign(item.style, { overflow: 'clip', boxSizing: 'border-box', minHeight: '0px' }) }
function release(item: HTMLElement): void { Object.assign(item.style, { overflow: '', boxSizing: '', minHeight: '' }) }

function open(el: Element, done: () => void): void {
  const item = el as HTMLElement
  if (quiet(item)) return done()
  const [full, none] = space(item)
  hold(item)
  item.animate({ opacity: [0, 1] }, timing('--m-base'))
  item.animate([none, full], timing('--m-base')).finished.then(() => { release(item); done() }, done)
}
function close(el: Element, done: () => void): void {
  const item = el as HTMLElement
  if (quiet(item)) return done()
  const [full, none] = space(item)
  hold(item)
  item.style.pointerEvents = 'none'
  item.animate({ opacity: [1, 0] }, { ...timing('--m-quick'), fill: 'forwards' })
  item.animate([full, none], { ...timing('--m-base', '--m-quick'), fill: 'forwards' }).finished.then(done, done)
}

// pin：删掉的那一项钉在原处、宽高不变，离开排版。先放到定位容器的左上角量一次，再挪回原处，不用去找它的定位容器是谁。
// 有项在淡出时，补位的等一等（--ui-list-wait），等最后一个淡完再恢复
// pin: the removed item is pinned where it was, at its size and out of the flow; placing it at its containing block's corner and
// measuring once, then moving it back, saves finding which block that is. While items fade out, closing up waits
// (--ui-list-wait) until the last one has gone
let leaving = 0
let box: HTMLElement | null = null
function pinOut(el: Element): void {
  const item = el as HTMLElement
  const was = item.getBoundingClientRect()
  Object.assign(item.style, { position: 'absolute', left: '0', top: '0', margin: '0', boxSizing: 'border-box', width: `${was.width}px`, height: `${was.height}px` })
  const at = item.getBoundingClientRect()
  item.style.left = `${was.left - at.left}px`
  item.style.top = `${was.top - at.top}px`
  box = item.parentElement
  if (leaving++ === 0) box?.style.setProperty('--ui-list-wait', 'var(--m-quick)')
}
function gone(): void {
  if (--leaving === 0) box?.style.removeProperty('--ui-list-wait')
}
</script>

<template>
  <TransitionGroup v-if="pin" :name="still ? 'ui-list-still' : 'ui-list'" move-class="ui-list-move" @before-leave="pinOut" @after-leave="gone"><slot /></TransitionGroup>
  <TransitionGroup v-else :css="false" move-class="ui-list-move" @enter="open" @leave="close"><slot /></TransitionGroup>
</template>
