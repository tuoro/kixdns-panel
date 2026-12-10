/**
 * 让那一行（一张卡）在视野里；fresh 时闪一下淡绿底，说明它刚改过、刚加上，不用再弹提示。
 *
 * Bring the row (or card) into view; with fresh it flashes a pale green to show it was just changed or added, so no toast is needed.
 */
export function reveal(el: HTMLElement | null, fresh = false): void {
  if (!el) return
  const box = el.getBoundingClientRect()
  // 刚加上的还在撑开：按长成以后的高度算 / One just added is still opening: judged by its full height
  if (box.top < 0 || box.top + Math.max(box.height, el.scrollHeight) > window.innerHeight) el.scrollIntoView({ block: 'center' })
  if (!fresh) return
  // 闪完就摘掉，下次还能再闪；里面别的动画（加载圈）结束时冒上来的不算 / Removed once it has played so it can flash again; animations
  // ending inside it (a spinner) bubble up and do not count
  const over = (event: AnimationEvent) => {
    if (event.target !== el) return
    el.classList.remove('is-fresh')
    el.removeEventListener('animationend', over)
  }
  el.classList.add('is-fresh')
  el.addEventListener('animationend', over)
}

/** 回到规则列表后，那一行在视野里并拿到焦点 / Back on the rule list, the row is in view and has the focus */
export function revealRule(id: number | null | undefined, fresh = false): void {
  if (id === null || id === undefined) return
  requestAnimationFrame(() => {
    const row = document.querySelector<HTMLElement>(`[data-rule="${id}"]`)
    reveal(row, fresh)
    row?.querySelector<HTMLElement>('.rrow__main')?.focus({ preventScroll: true })
  })
}
