// Treat everything supplied by the page as data, including selectors and
// interpolation markers. Only this process chooses the generated Soli verbs.
function literal(text) {
  return JSON.stringify(text.replace(/[\x00-\x08\x0b\x0c\x0e-\x1f]/g, ''))
    .replace(/#(?=\{)/g, '\\u0023')
}

function observe(origin) {
  if (location.origin !== origin || window !== window.top) return
  const selector = element => {
    const parts = []
    for (let e = element; e; e = e.parentElement) {
      if (e.id && document.querySelectorAll('#' + CSS.escape(e.id)).length === 1) {
        parts.unshift('#' + CSS.escape(e.id))
        break
      }
      const siblings = Array.from(e.parentElement?.children || [e])
      parts.unshift(e.localName + ':nth-child(' + (siblings.indexOf(e) + 1) + ')')
    }
    return parts.join(' > ')
  }
  document.addEventListener('click', event => {
    if (!event.isTrusted) return
    const e = event.target.closest('button,a,[role=button],input[type=submit],input[type=button]')
    if (e) window.soliRecord('click', selector(e))
  }, true)
  document.addEventListener('change', event => {
    const e = event.target
    if (!event.isTrusted || !e.matches('input,textarea,select')) return
    const target = selector(e)
    if (e.type === 'checkbox') return window.soliRecord(e.checked ? 'check' : 'uncheck',target)
    if (e.type === 'radio') return window.soliRecord('choose',target)
    if (e.tagName === 'SELECT') return window.soliRecord('select_option',target,e.value)
    if (['file','hidden'].includes(e.type)) return
    if (e.type === 'password' || /pass|secret|token|cc-|one-time-code/i.test([e.autocomplete,e.name,e.id].join(' ')))
      return window.soliRecord('fill_in',target,'REPLACE_ME')
    window.soliRecord('fill_in',target,e.value)
  }, true)
}

async function record(page, start) {
  const url = new URL(start)
  if (!['http:','https:'].includes(url.protocol) || url.username || url.password)
    throw Error('Provide an HTTP(S) URL without credentials')
  const steps = ['visit(' + literal(url.pathname + url.search + url.hash) + ')']
  const actions = new Map([['click',1],['check',1],['uncheck',1],['choose',1],['select_option',2],['fill_in',2]])
  await page.exposeBinding('soliRecord', ({frame}, verb, ...args) => {
    if (frame !== page.mainFrame() || new URL(frame.url()).origin !== url.origin) return
    if (actions.get(verb) !== args.length || args.some(s => typeof s !== 'string')) return
    steps.push(verb + '(' + args.map(literal).join(', ') + ')')
  })
  await page.addInitScript(observe,url.origin)
  let last = url.pathname
  page.on('framenavigated', frame => {
    if (frame !== page.mainFrame()) return
    const current = new URL(frame.url())
    if (current.origin === url.origin) last = current.pathname
  })
  await page.goto(url.href)
  await page.waitForEvent('close',{timeout:0})
  steps.push('assert_page_path(' + literal(last) + ')','assert_no_page_errors()')
  return ['describe("Recorded journey") do','  test("replays the journey") do',
    ...steps.map(s => '    ' + s),'  end','end'].join('\n')
}

async function main() {
  const { chromium } = require('playwright')
  const browser = await chromium.launch({headless:false, executablePath:process.argv[2] || undefined})
  try {
    console.error('Record a journey with test data. Close the tab to print the Soli spec.')
    console.log(await record(await browser.newPage(),process.argv[1]))
  } finally { await browser.close() }
}
module.exports = {record, literal}
