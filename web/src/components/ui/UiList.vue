<script lang="ts">
import { Fragment, TransitionGroup, defineComponent, h, onBeforeUpdate, onMounted, onUpdated, type VNode } from 'vue'

// 列表的增删和换位。不加外层元素，包在 v-for 外面就行，排版一点不变。
// 换位：换了位置的项滑到新位置。位置按列表自己的容器量，整个列表跟着上面的东西挪了不算换位。
// 竖着排的列表（默认）：新加的一项撑开自己那一行、同时淡入；删掉的一项先淡出，再收起自己那一行。它一直在排版里，所以下面的东西
// （列表里的、列表外的）都跟着它平滑地让开、补上，不跳，也不叠在一起。
// 栅格、横着折行的列表（pin）：删掉的一项钉在原处淡出，后面的等它淡完再滑过去补位；新加的从上面淡进来。
// 正在离开的一项不再接点按、不再被读屏读到。只有一次加一项、删一项、挪一项才动：一下子进出好几项（导入、重新读取、第一次读到数据、
// 放弃修改）直接换成结果；换筛选、搜索时也是，stillOn 一变，紧接着那次更新不做动画。拖动时跟着指针的东西（data-instant）也不做。
// A list's additions, removals and moves. It adds no element: wrap it round the v-for and the layout stays as it was. Moved items
// slide to their new place; positions are measured against the list's own container, so the whole list shifting with what is above
// it is no move. A vertical list (the default): a new item opens its own row as it fades in; a removed one fades first, then closes
// its row. It stays in the flow throughout, so whatever follows, in the list or after it, moves aside and closes up smoothly: nothing
// jumps and nothing overlaps. A grid or a wrapping row (pin): a removed item is pinned where it was and fades, and the rest slide over
// once it has gone; a new one fades in from above. An item on its way out takes no presses and is not read out. Only adding,
// removing or moving one item moves: several coming or going at once (an import, a re-read, the first data arriving, discarding
// edits) swap straight to the result, and so does a change of filter or search: when stillOn changes, the update that follows does
// not move. Nor does anything that follows the pointer in a drag (data-instant).
export default defineComponent({
  props: { stillOn: { type: null, default: undefined }, pin: Boolean },
  setup(props, { slots }) {
    // 列表里现在有的项：进场时记上（第一次显示的也是），离场时划掉 / The items in the list now: noted on entering (the first render's
    // too) and struck off on leaving
    const items = new Set<HTMLElement>()
    let ready = false
    onMounted(() => { ready = true })
    // 这一次更新安静地换（一下子进出好几项、换了筛选、跟着指针的项进出），渲染时定、更新完放下
    // This update swaps quietly (several items at once, a new filter, an item following the pointer): set at render, cleared after
    let calm = false

    const token = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim()
    const timing = (duration: string, delay?: string): KeyframeAnimationOptions =>
      ({ duration: parseFloat(token(duration)), delay: delay ? parseFloat(token(delay)) : 0, easing: token('--ease-spring') })
    const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches
    // 跟着指针的项（data-instant）进出时，被它挤动的也不滑 / When an item following the pointer (data-instant) comes or goes, what it
    // pushes does not slide either
    const quiet = (item: HTMLElement) => {
      if ('instant' in item.dataset) calm = true
      return !ready || calm || reduced()
    }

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
    const hold = (item: HTMLElement) => Object.assign(item.style, { overflow: 'clip', boxSizing: 'border-box', minHeight: '0px' })

    function enter(el: Element, done: () => void): void {
      const item = el as HTMLElement
      items.add(item)
      if (quiet(item)) return done()
      if (props.pin) {
        item.animate([{ opacity: 0, transform: `translateY(calc(${token('--move-1')} * -1))` }, {}], timing('--m-base')).finished.then(done, done)
        return
      }
      const [full, none] = space(item)
      hold(item)
      item.animate({ opacity: [0, 1] }, timing('--m-base'))
      item.animate([none, full], timing('--m-base')).finished.then(() => { Object.assign(item.style, { overflow: '', boxSizing: '', minHeight: '' }); done() }, done)
    }

    // 删掉的项钉在原处时，补位的等它淡完 / While a removed item is pinned in place, closing up waits for it to fade
    let wait = false
    function leave(el: Element, done: () => void): void {
      const item = el as HTMLElement
      items.delete(item)
      item.inert = true
      item.setAttribute('aria-hidden', 'true')
      if (quiet(item)) return done()
      if (props.pin) {
        // 先放到定位容器的左上角量一次，再挪回原处：不用去找它的定位容器是谁 / Placed at its containing block's corner and measured
        // once, then moved back: no need to find which block that is
        const was = item.getBoundingClientRect()
        Object.assign(item.style, { position: 'absolute', left: '0', top: '0', margin: '0', boxSizing: 'border-box', width: `${was.width}px`, height: `${was.height}px` })
        const at = item.getBoundingClientRect()
        Object.assign(item.style, { left: `${was.left - at.left}px`, top: `${was.top - at.top}px` })
        wait = true
        item.animate({ opacity: [1, 0] }, { ...timing('--m-quick'), fill: 'forwards' }).finished.then(done, done)
        return
      }
      const [full, none] = space(item)
      hold(item)
      item.animate({ opacity: [1, 0] }, { ...timing('--m-quick'), fill: 'forwards' })
      item.animate([full, none], { ...timing('--m-base', '--m-quick'), fill: 'forwards' }).finished.then(done, done)
    }

    // 换位：更新前后各量一次每一项相对容器的位置，挪了的从原处滑过去；上一回还没滑完的接着从眼下的位置滑
    // Moves: each item's place relative to its container is measured before and after the update, and those that moved slide over
    // from where they were; one still sliding from last time carries on from where it is now
    const place = (item: HTMLElement) => {
      const box = item.getBoundingClientRect()
      const container = item.parentElement!.getBoundingClientRect()
      return { x: box.left - container.left, y: box.top - container.top }
    }
    const sliding = new WeakMap<HTMLElement, Animation>()
    let before = new Map<HTMLElement, { x: number; y: number }>()
    onBeforeUpdate(() => { before = new Map([...items].map((item) => [item, place(item)])) })
    onUpdated(() => {
      const closing = wait
      const skip = calm
      wait = calm = false
      if (skip || reduced()) return
      for (const [item, was] of before) {
        if (!items.has(item)) continue
        const now = place(item)
        const dx = was.x - now.x
        const dy = was.y - now.y
        if (!dx && !dy) continue
        sliding.get(item)?.cancel()
        item.classList.add('ui-list-move')
        const run = item.animate([{ transform: `translate(${dx}px, ${dy}px)` }, { transform: 'none' }], timing('--m-base', closing ? '--m-quick' : undefined))
        sliding.set(item, run)
        run.finished.then(() => item.classList.remove('ui-list-move'), () => {})
      }
    })

    // 列表里各项的 key：带 key 的就是一项（<template v-for> 那种整块算一项），不带的往里找 / The items' keys: anything keyed is one item
    // (a whole <template v-for> block counts as one), and unkeyed fragments are looked into
    const keysOf = (nodes: VNode[] | undefined, into: unknown[] = []): unknown[] => {
      for (const node of nodes ?? []) {
        if (node.key !== null) into.push(node.key)
        else if (node.type === Fragment) keysOf(node.children as VNode[], into)
      }
      return into
    }
    let keys = new Set<unknown>()
    let filter: unknown
    // 内容在这里展开，列表变化时是这个组件自己重绘，换位才量得到 / The content is rendered here, so a change to the list redraws this
    // component and the moves can be measured
    return () => {
      const content = slots.default?.()
      const next = new Set(keysOf(content))
      const changed = [...next].filter((key) => !keys.has(key)).length + [...keys].filter((key) => !next.has(key)).length
      calm = changed > 1 || props.stillOn !== filter
      keys = next
      filter = props.stillOn
      return h(TransitionGroup, { css: false, appear: true, onEnter: enter, onLeave: leave }, () => content)
    }
  },
})
</script>
