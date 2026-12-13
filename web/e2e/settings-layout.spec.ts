import { expect, test, type Page } from '@playwright/test'

// 设置行的控件排在文字旁边时，控件和左边整块文字（标题加说明）垂直居中：说明有几行、两边谁更高，都不影响。
// 这里在桌面 1280×800 和手机 390×844 下逐个分组量控件和文字块的中心，差超过 2 像素就算没居中；上下排的行不量。
// A setting row's control, when it sits beside the text, is centred on the whole text block (title plus note): however many lines the note
// takes and whichever of the two is taller. Every group is measured at 1280×800 and at 390×844, and a gap over 2px counts as not centred;
// stacked rows are not measured.

const VIEWPORTS = [
  { name: '桌面 1280×800', width: 1280, height: 800 },
  { name: '手机 390×844', width: 390, height: 844 },
]

interface RowOffset {
  viewport: string
  group: string
  row: string
  delta: number
}

// 等这一组的进入动画停下来再量 / Measure once the group's enter animation has settled
const settled = (page: Page) => page.waitForFunction(() => document.getAnimations().every((run) => run.playState !== 'running' || run.effect?.getTiming().iterations === Infinity))

// 控件那一格是行的第二个子元素：输入框、下拉框是 .ui-setrow__control，开关行的开关直接挂在行上
// The control cell is the row's second child: a box or select is .ui-setrow__control, a toggle row keeps the switch on the row itself
async function measureGroup(page: Page): Promise<{ row: string; delta: number }[]> {
  return page.evaluate(() => {
    const rows = Array.from(document.querySelectorAll<HTMLElement>('.settings-pane .ui-setrow'))
    const offsets: { row: string; delta: number }[] = []
    for (const row of rows) {
      const label = row.querySelector<HTMLElement>('.ui-setrow__label')
      const control = Array.from(row.children).find((child) => child !== label) as HTMLElement | undefined
      if (!label || !control) continue
      const labelBox = label.getBoundingClientRect()
      const controlBox = control.getBoundingClientRect()
      // 藏起来的那一格（Geo 数据的动作行）不算 / A hidden cell (the Geo actions row) is not measured
      if (!labelBox.width || !labelBox.height || !controlBox.width || !controlBox.height) continue
      // 控件从文字这一栏的左边界起，就是排在文字下面：不量 / A control starting in the text's own column sits under it: not measured
      if (controlBox.left < labelBox.right - 1) continue
      const delta = Math.abs(controlBox.top + controlBox.height / 2 - (labelBox.top + labelBox.height / 2))
      // 行名用名字那一行；没有字的行（Geo 数据的动作行）用控件上的可访问名 / The name line names the row; a row with no text (the Geo actions
      // row) takes the control's accessible name instead
      const own = (label.querySelector('span')?.textContent ?? '').trim()
      const accessible = control.querySelector('input[aria-label], select[aria-label], button[aria-label]')?.getAttribute('aria-label') ?? ''
      const title = (own || accessible || label.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 40) || '(没名字)'
      offsets.push({ row: title, delta: Math.round(delta * 10) / 10 })
    }
    return offsets
  })
}

test('设置行的控件和左边整块文字垂直居中', async ({ page }) => {
  const offsets: RowOffset[] = []
  for (const viewport of VIEWPORTS) {
    await page.setViewportSize({ width: viewport.width, height: viewport.height })
    // 先读一次分组名：手机上这时只看得见分组列表，窗格还没打开 / Read the group names once: on a phone this is the list, with the pane still closed
    await page.goto('/config?section=settings')
    await expect(page.locator('.settings-nav')).toBeVisible()
    const groups = await page.locator('.settings-nav .settings-nav__title').allTextContents()
    expect(groups.length, '设置页应该有多个分组').toBeGreaterThan(1)
    for (const [index, group] of groups.entries()) {
      // 每一组都从这一页重新进：手机上打开一组以后分组列表就收起来了
      // Every group starts from the page again: opening one on a phone hides the group list
      await page.goto('/config?section=settings')
      await page.locator('.settings-nav__item').nth(index).click()
      await expect(page.locator('.settings-pane')).toBeVisible()
      // 「过期缓存」这一组里把「过期后继续用旧结果」打开：带说明的开关那一行才出现，手机上的开关要和说明的中心对齐
      // Turn on 过期后继续用旧结果 in 过期缓存: it brings out the toggle row with a note, whose switch has to line up with the note's centre on a phone
      const reveal = page.locator('.ui-setrow--toggle', { hasText: '过期后继续用旧结果' })
      if (await reveal.count()) {
        await reveal.click()
        await expect(page.locator('.ui-setrow--toggle', { hasText: '刷新失败后重新计时' })).toBeVisible()
      }
      await settled(page)
      expect(await page.locator('.settings-pane h2').first().textContent(), `点了「${group.trim()}」以后该是这一组`).toContain(group.trim())
      for (const offset of await measureGroup(page)) offsets.push({ ...offset, viewport: viewport.name, group: group.trim() })
    }
  }
  // 量到的行要够多，不然前面的量法本身就有问题 / Enough rows must be measured, or the measuring itself is off
  expect(offsets.length, '没量到几行控件在文字旁边的设置').toBeGreaterThan(20)
  const off = offsets.filter((offset) => offset.delta > 2)
  expect(
    off.map((offset) => `${offset.viewport} · ${offset.group}「${offset.row}」：控件和文字块的中心差 ${offset.delta}px`),
    '控件没有和左边整块文字垂直居中',
  ).toEqual([])
})
