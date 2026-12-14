async function (find, selector, action) {
  const el = find(selector, action === 'click')
  if (!el) return 'no match'
  const inspect = () => {
    if (!el.isConnected) return 'detached'
    if (el.matches(':disabled') || el.closest('[aria-disabled=true],[inert]')) return 'disabled'
    if (action === 'fill' && (el.readOnly || el.getAttribute('aria-readonly') === 'true')) return 'read-only'
    const r = el.getBoundingClientRect()
    if (!r.width || !r.height || getComputedStyle(el).visibility !== 'visible') return 'hidden'
    const x = (Math.max(0,r.left) + Math.min(innerWidth,r.right)) / 2
    const y = (Math.max(0,r.top) + Math.min(innerHeight,r.bottom)) / 2
    if (!el.contains(document.elementFromPoint(x,y))) return 'covered or outside the viewport'
    return [x,y,r.width,r.height]
  }
  el.scrollIntoView({block:'center', inline:'center',behavior:'instant'})
  const start = inspect()
  if (!Array.isArray(start)) return start
  await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))
  const end = inspect()
  if (!Array.isArray(end)) return end
  if (start.some((n,i) => n !== end[i])) return 'moving'
  return end
}
