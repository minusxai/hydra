// The guides are ordinary HTML. These enhancements work over file:// too.
(() => {
  const menu = document.querySelector('#menu')
  const sidebar = document.querySelector('#sidebar')
  const dialog = document.querySelector('#finder')
  const query = document.querySelector('#query')
  const results = document.querySelector('#results')

  function toggleMenu(open) {
    sidebar.classList.toggle('open', open)
    menu.setAttribute('aria-expanded', String(open))
  }
  menu.onclick = () => toggleMenu(!sidebar.classList.contains('open'))
  document.addEventListener('click', event => {
    if (!menu.contains(event.target) && !sidebar.contains(event.target)) toggleMenu(false)
  })
  const active = sidebar.querySelector('[aria-current]')
  if (active.offsetTop + active.offsetHeight > sidebar.clientHeight) {
    sidebar.scrollTop = active.offsetTop - sidebar.clientHeight / 2
  }

  const outline = [...document.querySelectorAll('#outline a')]
  function highlight() {
    const bottom = window.scrollY + innerHeight >= document.documentElement.scrollHeight - 1
    const current = bottom ? outline[outline.length - 1] : outline.filter(a => document.getElementById(a.hash.slice(1)).getBoundingClientRect().top <= 110).pop()
    for (const link of outline) link.classList.toggle('active', link === current)
  }
  window.addEventListener('scroll', highlight, {passive: true})
  highlight()

  function search() {
    const words = query.value.toLowerCase().trim().split(/\s+/)
    const hits = []
    for (const [href, page, section, body] of guides) {
      if (!words[0] && href.includes('#')) continue
      const title = (page + ' ' + section).toLowerCase()
      const text = title + ' ' + body.toLowerCase()
      if (!words.every(word => text.includes(word))) continue
      const rank = words.filter(word => title.includes(word)).length
      hits.push({href, page, section, rank})
    }
    results.replaceChildren()
    document.querySelector('#result-count').textContent = hits.length
      ? 'Showing ' + Math.min(hits.length, 20) + ' results' : 'No matching guides'
    if (!hits.length) results.textContent = 'No matching guides. Try “runner”, “WireGuard”, “NetBird” or “volume”.'
    for (const hit of hits.sort((a,b) => b.rank - a.rank).slice(0, 20)) {
      const link = document.createElement('a')
      link.href = hit.href
      link.textContent = hit.section
      if (hit.page !== hit.section) {
        const context = document.createElement('span')
        context.textContent = hit.page
        link.append(context)
      }
      link.onclick = () => dialog.close()
      results.append(link)
    }
  }
  function openSearch() {
    toggleMenu(false)
    dialog.showModal()
    search()
    query.focus()
    query.select()
  }
  document.querySelector('#search').onclick = openSearch
  document.querySelector('#close').onclick = () => dialog.close()
  dialog.onclick = e => {
    if (e.target === dialog) dialog.close()
  }
  query.oninput = search
  document.addEventListener('keydown', e => {
    if (dialog.open) {
      if (e.key === 'Escape') {
        e.preventDefault()
        dialog.close()
      }
      if (e.key === 'Enter' && e.target === query) results.firstElementChild?.click()
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        const links = [query, ...results.querySelectorAll('a')]
        const index = links.indexOf(e.target)
        if (index < 0) return
        e.preventDefault()
        links[(index + (e.key === 'ArrowDown' ? 1 : links.length - 1)) % links.length].focus()
      }
    } else if (e.key === '/' || ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k')) {
      if (e.target.isContentEditable || e.target.matches?.('input,textarea,select')) return
      e.preventDefault()
      openSearch()
    } else if (e.key === 'Escape' && sidebar.classList.contains('open')) {
      toggleMenu(false)
      menu.focus()
    }
  })

  // Only wide tables need a scroll cue and a keyboard stop.
  const tableSizes = new ResizeObserver(entries => {
    for (const {target: table} of entries) {
      const wide = table.scrollWidth > table.clientWidth
      table.previousElementSibling.hidden = !wide
      if (wide) table.tabIndex = 0
      else table.removeAttribute('tabindex')
    }
  })
  for (const table of document.querySelectorAll('article table')) {
    const hint = document.createElement('p')
    hint.className = 'table-hint'
    hint.textContent = 'Scroll sideways to see all columns →'
    hint.hidden = true
    table.before(hint)
    tableSizes.observe(table)
  }

  for (const code of document.querySelectorAll('pre > code')) {
    const button = document.createElement('button')
    button.type = 'button'
    button.className = 'copy'
    button.setAttribute('aria-label', 'Copy ' + (code.id === 'workflow-yaml' ? 'workflow YAML' : 'code example'))
    button.textContent = 'Copy'
    button.onclick = async () => {
      try {
        await navigator.clipboard.writeText(code.textContent.trimEnd())
        button.textContent = 'Copied'
      } catch {
        const range = document.createRange()
        range.selectNodeContents(code)
        const selection = window.getSelection()
        selection.removeAllRanges()
        selection.addRange(range)
        button.textContent = 'Selected'
      }
      document.querySelector('#copied').textContent = button.textContent + ' code example'
      setTimeout(() => { button.textContent = 'Copy' }, 1800)
    }
    code.after(button)
  }
})()
