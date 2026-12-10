import type { ObjectDirective } from 'vue'

// 脚本里做的动效也用 tokens.css 的时长和弹簧曲线：改一处，CSS 和脚本一起变
// Motion run from script takes its durations and the spring from tokens.css too, so one change moves CSS and script alike
export const token = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim()

export const timing = (duration: string, delay?: string): KeyframeAnimationOptions =>
  ({ duration: parseFloat(token(duration)), delay: delay ? parseFloat(token(delay)) : 0, easing: token('--ease-spring') })

export const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches

// 动高度的时候：里面的东西不溢出来，高度按边框盒算，最小高度不挡着；动完放开
// While its height moves: the content is clipped, height counts the border box and min-height stays out of the way; let go after
export const hold = (el: HTMLElement) => Object.assign(el.style, { overflow: 'clip', boxSizing: 'border-box', minHeight: '0px' })
export const release = (el: HTMLElement) => Object.assign(el.style, { overflow: '', boxSizing: '', minHeight: '' })

const before = new WeakMap<HTMLElement, number>()
const sizing = new WeakMap<HTMLElement, Animation>()

/**
 * 换了一种说法时，新的话从模糊里淡入，不硬切；值是「哪一种」，同一种里的走秒、计数照常变，不算换。
 * v-swap.block 用在一整块内容上（换了页签、换了选项）：高度从原来的平滑变到新的，内容淡入；大块不做模糊。减少动效时只淡入。
 *
 * When the line switches to another kind, the new words fade in from a blur instead of cutting; the value names the kind, so
 * seconds and counts changing within one kind are no switch. v-swap.block is for a whole block of content (another tab, another
 * choice): its height eases from the old to the new and the content fades in, without blur on a large area. With reduced motion
 * it only fades.
 */
export const vSwap: ObjectDirective<HTMLElement> = {
  beforeUpdate(el, { value, oldValue, modifiers }) {
    // 上一回还没动完：从眼下的高度接着动 / Still moving from last time: carry on from the height it has now
    if (modifiers.block && value !== oldValue) before.set(el, el.getBoundingClientRect().height)
  },
  updated(el, { value, oldValue, modifiers }) {
    if (value === oldValue) return
    const still = reduced()
    el.animate({ opacity: [0, 1], ...(still || modifiers.block ? {} : { filter: ['blur(.1em)', 'none'] }) }, timing('--m-quick'))
    if (!modifiers.block || still) return
    sizing.get(el)?.cancel()
    const from = before.get(el)
    const to = el.getBoundingClientRect().height
    if (from === undefined || from === to) { release(el); return }
    hold(el)
    const run = el.animate({ height: [`${from}px`, `${to}px`] }, timing('--m-base'))
    sizing.set(el, run)
    // 被下一回接走的那次不放开 / A run taken over by the next one lets nothing go
    run.finished.then(() => release(el), () => undefined)
  },
}
