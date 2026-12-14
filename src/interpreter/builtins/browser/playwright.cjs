// Optional backend. Stdin/stdout are one request/reply per line, never page JS.
const readline = require('node:readline')
let browser, context, page, frame, viewport, recording
const errors = []
const routes = new Map()
const sessions = new WeakMap()
const note = message => {
  if (errors.length < 50) errors.push(message.slice(0, 4096))
}
function watch(p) {
  p.on('pageerror', e => note(e.message))
  p.on('console', m => {
    // Browser network diagnostics (including HTTP 422) have no JS arguments.
    // Keep console.error calls even when their text looks like a network error.
    if (m.type() === 'error' && m.args().length > 0) note(m.text())
  })
  p.on('dialog', d => {
    note('Dismissed ' + d.type() + ': ' + d.message())
    d.dismiss().catch(() => {})
  })
}
async function finish() {
  if (!context) return
  const previous = context
  context = page = frame = null
  try {
    if (recording.trace) await previous.tracing.stop({path: recording.trace})
  } finally {
    await previous.close() // flush WebM files before reporting success
  }
}
async function execute(op, a) {
  switch (op) {
    case 'start': {
      if (!browser) {
        const pw = require('playwright')
        const executablePath = a.engine === 'chromium' ? a.chrome : undefined
        browser = await pw[a.engine].launch({headless: !a.headed, executablePath})
      }
      errors.length = 0
      routes.clear()
      recording = a
      viewport = a.viewport
      context = await browser.newContext({
        viewport: {width: viewport.width, height: viewport.height},
        deviceScaleFactor: viewport.scale, hasTouch: viewport.mobile,
        isMobile: a.engine === 'firefox' ? undefined : viewport.mobile,
        recordVideo: a.video ? {dir:a.video} : undefined
      })
      context.setDefaultTimeout(10000)
      context.on('page', watch)
      if (a.trace) await context.tracing.start({screenshots:true, snapshots:true, sources:false})
      page = await context.newPage()
      return
    }
    case 'end': return finish()
    case 'navigate': frame = null; await page.goto(a); return
    case 'evaluate': return (frame || page).evaluate(a)
    case 'click': {
      let [x,y] = a
      if (frame) {
        const owner = await frame.frameElement()
        try {
          const box = await owner.boundingBox()
          if (!box) throw Error('iframe is not visible')
          const border = await owner.evaluate(e => [e.clientLeft,e.clientTop])
          x += box.x + border[0]
          y += box.y + border[1]
        } finally { await owner.dispose() }
      }
      return page.mouse.click(x,y)
    }
    case 'press': return page.keyboard.press(a)
    case 'insert': return page.keyboard.insertText(a)
    case 'viewport':
      if (viewport.mobile !== a.mobile || viewport.scale !== a.scale)
        throw Error('Declare mobile and scale on the suite before opening a Playwright context')
      viewport = a
      return page.setViewportSize({width:a.width,height:a.height})
    case 'screenshot': return (await page.screenshot()).toString('base64')
    case 'cookie': return context.addCookies([a])
    case 'cookies': return (await context.cookies(a)).map(c => [c.name,c.value])
    case 'errors': return errors
    case 'newTab': page = await context.newPage(); frame = null; return
    case 'count': return context.pages().length
    case 'tab': {
      const next = context.pages()[a]
      if (!next) throw Error('No tab at index ' + a)
      await next.bringToFront()
      page = next
      frame = null
      return
    }
    case 'frame': {
      if (!a) { frame = null; return }
      const owner = await page.waitForSelector(a, {strict:true})
      try {
        const next = await owner.contentFrame()
        if (!next) throw Error('Expected an iframe at ' + a)
        frame = next
      } finally { await owner.dispose() }
      return
    }
    case 'cdp':
      if (!sessions.has(page)) sessions.set(page, await context.newCDPSession(page))
      return sessions.get(page).send(a.method,a.params)
    case 'mock':
      if (!routes.size) await context.route(url => routes.has(url.href), route => {
        const reply = routes.get(route.request().url())
        return reply ? route.fulfill(reply) : route.continue()
      })
      routes.set(a.url,a.reply)
      return
    case 'shutdown': await finish(); if (browser) await browser.close(); return
    default: throw Error('Unknown browser operation: ' + op)
  }
}
async function run() {
  for await (const line of readline.createInterface({input:process.stdin})) {
    const {op,args} = JSON.parse(line)
    try {
      const value = await execute(op,args)
      console.log(JSON.stringify({value:value ?? null}))
    } catch (e) {
      console.log(JSON.stringify({error:e.message}))
    }
    if (op === 'shutdown') return
  }
  if (browser) await browser.close()
}
run().catch(e => { console.error(e); process.exitCode = 1 })
