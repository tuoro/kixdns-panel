<script setup lang="ts">
// v-if 挂上的弹层（对话框、抽屉、菜单）要拿掉时，先照常关上，等关上的过渡走完再从页面上移走，不是一下子没了。
// 只等过渡：里面转着的加载圈之类一直在动的不算。
// A layer mounted with v-if (a dialog, a drawer, a menu) is closed as usual when it goes, and only taken off the page once the
// closing transition has run, instead of vanishing. Only transitions are waited for: a spinner turning inside does not count.
function leave(el: Element, done: () => void): void {
  if (el instanceof HTMLDialogElement) el.close()
  else if (el instanceof HTMLElement && el.matches(':popover-open')) el.hidePopover()
  const closing = el.getAnimations({ subtree: true }).filter((run) => run instanceof CSSTransition)
  void Promise.all(closing.map((run) => run.finished)).then(done, done)
}
</script>

<template>
  <Transition :css="false" @leave="leave"><slot /></Transition>
</template>
