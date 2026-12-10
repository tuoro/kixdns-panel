import type { ObjectDirective } from 'vue'

// 脚本里做的动效也用 tokens.css 的时长和弹簧曲线：改一处，CSS 和脚本一起变
// Motion run from script takes its durations and the spring from tokens.css too, so one change moves CSS and script alike
export const token = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim()

export const timing = (duration: string, delay?: string): KeyframeAnimationOptions =>
  ({ duration: parseFloat(token(duration)), delay: delay ? parseFloat(token(delay)) : 0, easing: token('--ease-spring') })

export const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches

/**
 * 换了一种说法时，新的话从模糊里淡入，不硬切；值是「哪一种」，同一种里的走秒、计数照常变，不算换。减少动效时只淡入。
 *
 * When the line switches to another kind, the new words fade in from a blur instead of cutting; the value names the kind, so
 * seconds and counts changing within one kind are no switch. With reduced motion they only fade.
 */
export const vSwap: ObjectDirective<HTMLElement> = {
  updated(el, { value, oldValue }) {
    if (value === oldValue) return
    el.animate({ opacity: [0, 1], ...(reduced() ? {} : { filter: ['blur(.1em)', 'none'] }) }, timing('--m-quick'))
  },
}
