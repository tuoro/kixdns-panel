/**
 * 回到规则列表后，那一行在视野里并拿到焦点；fresh 时闪一下淡绿底，说明这一行刚改过、刚加上，不用再弹提示。
 *
 * Back on the rule list, the row is in view and has the focus; with fresh it flashes a pale green to show it was just changed or
 * added, so no toast is needed.
 */
export function revealRule(id: number | null | undefined, fresh = false): void {
  if (id === null || id === undefined) return
  requestAnimationFrame(() => {
    const row = document.querySelector<HTMLElement>(`[data-rule="${id}"]`)
    if (!row) return
    const box = row.getBoundingClientRect()
    if (box.top < 0 || box.bottom > window.innerHeight) row.scrollIntoView({ block: 'center' })
    row.querySelector<HTMLElement>('.rrow__main')?.focus({ preventScroll: true })
    if (!fresh) return
    // 闪完就摘掉，下次还能再闪；行里别的动画（加载圈）结束时冒上来的不算 / Removed once it has played so it can flash again; animations
    // ending inside the row (a spinner) bubble up and do not count
    const over = (event: AnimationEvent) => {
      if (event.target !== row) return
      row.classList.remove('is-fresh')
      row.removeEventListener('animationend', over)
    }
    row.classList.add('is-fresh')
    row.addEventListener('animationend', over)
  })
}
