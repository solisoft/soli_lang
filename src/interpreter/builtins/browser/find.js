function (selector, clickable = false) {
  const clean = s => (s || '').trim().replace(/\s+/g, ' ')
  const all = css => Array.from(document.querySelectorAll(css))
  if (selector.startsWith('soli-role:')) {
    const [role, name] = JSON.parse(selector.slice(10))
    const implicit = {
      a: e => e.hasAttribute('href') ? 'link' : '',
      button:'button', textarea:'textbox', summary:'button',
      nav:'navigation', main:'main', article:'article', aside:'complementary',
      ul:'list', ol:'list', li:'listitem', img:'img', table:'table',
      tr:'row', td:'cell', th:'columnheader', option:'option', dialog:'dialog',
      select:e => e.multiple || e.size>1 ? 'listbox' : 'combobox',
      input:e => ({checkbox:'checkbox',radio:'radio',range:'slider',
        number:'spinbutton',submit:'button',button:'button',reset:'button',
        search:'searchbox',text:'textbox',url:'textbox',tel:'textbox',email:'textbox'})[e.type]
    }
    const matches = all('*').filter(e => {
      const tag=e.localName
      const fallback=implicit[tag]
      const actual=e.getAttribute('role')?.split(' ')[0] ||
        (typeof fallback==='function' ? fallback(e) : fallback) ||
        (/^h[1-6]$/.test(tag) ? 'heading' : '')
      if (role !== actual || e.closest('[hidden],[aria-hidden=true]') ||
          !e.getClientRects().length || getComputedStyle(e).visibility !== 'visible') return false
      if (name === null) return true
      const refs = (e.getAttribute('aria-labelledby') || '').split(/\s+/)
        .map(id => document.getElementById(id)?.textContent).join(' ')
      const labels = Array.from(e.labels || [], l => l.textContent).join(' ')
      return clean(clean(refs) || e.getAttribute('aria-label') || labels || e.alt ||
        (tag === 'input' && role === 'button' ? e.value : '') || e.innerText || e.title) === clean(name)
    })
    if (matches.length > 1) throw Error('Ambiguous role: ' + selector)
    return matches[0] || null
  }
  let match
  try { match = document.querySelector(selector) } catch {}
  if (match) return match
  if (clickable) {
    const candidates = all('a,button,input[type=submit],input[type=button],[role=button]')
    const label = e => (e.value || e.textContent || '').trim()
    return candidates.find(e => label(e) === selector) ||
      candidates.find(e => label(e).includes(selector)) || null
  }
  const label = all('label').find(e => e.textContent.trim() === selector && e.control)
  return label?.control || all('input,textarea,select,button')
    .find(e => e.name === selector || e.placeholder === selector) || null
}
