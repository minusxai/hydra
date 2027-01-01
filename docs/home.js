// Illustrative only. GitHub chooses among eligible self-hosted runners.
const stages = {
  queue: ['Waiting', 'GitHub queues the job.', 'The workflow requests [self-hosted, hydra, linux]. The desktop is listening. If no matching runner is idle, the job waits.'],
  run: ['Running tests', 'GitHub assigns the job.', 'The desktop runs the tests in a fresh Linux container. Follow the logs and see the result in Actions.'],
  replace: ['Fresh runner', 'Hydra replaces the runner.', 'The used runner is removed. A fresh single-use runner listens for the next job under the same resource budget.'],
}

const diagram = document.querySelector('.diagram')
const caption = document.querySelector('.schematic figcaption')
const buttons = document.querySelectorAll('[data-stage]')
for (const button of buttons) {
  button.addEventListener('click', () => {
    const stage = button.dataset.stage
    const [status, heading, explanation] = stages[stage]
    for (const other of buttons) other.setAttribute('aria-pressed', String(other === button))
    diagram.dataset.active = stage
    document.getElementById('runner-state').textContent = status
    const title = document.createElement('strong')
    title.textContent = heading
    caption.replaceChildren(title, ' ' + explanation)
  })
}

function detectInstallPlatform(nav = navigator) {
  const hint = [
    nav && nav.userAgentData && nav.userAgentData.platform,
    nav && nav.platform,
    nav && nav.userAgent,
  ]
    .filter(Boolean)
    .join(' ')
  if (/\b(windows|win32|win64|wow64)\b/i.test(hint)) return 'windows'
  if (/\b(mac\s*os|macos|macintosh|macintel|macppc|mac68k|darwin)\b/i.test(hint)) return 'macos'
  if (/\b(linux|x11)\b/i.test(hint)) return 'linux'
  return 'macos'
}

async function copyInstallCommand(text, codeEl) {
  if (navigator.clipboard && window.isSecureContext) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // Fall through to selection copy below.
    }
  }
  const helper = document.createElement('textarea')
  helper.value = text
  helper.setAttribute('readonly', '')
  helper.style.position = 'fixed'
  helper.style.top = '0'
  helper.style.left = '0'
  helper.style.opacity = '0'
  helper.style.pointerEvents = 'none'
  document.body.appendChild(helper)
  helper.select()
  let copied = false
  try {
    copied = document.execCommand('copy')
  } catch {
    copied = false
  }
  helper.remove()
  if (!copied && codeEl && window.getSelection) {
    const range = document.createRange()
    range.selectNodeContents(codeEl)
    const selection = window.getSelection()
    selection.removeAllRanges()
    selection.addRange(range)
  }
  return copied
}

const installSection = document.getElementById('install')
const installBox = document.getElementById('install-box')
const installButtons = document.querySelectorAll('[data-install-os]')
const installPanels = document.querySelectorAll('[data-install-panel]')
const installShells = document.querySelectorAll('[data-install-shell]')
const installNotes = document.querySelectorAll('[data-install-note]')
const copyLive = document.querySelector('[data-copy-live]')

if (installSection && installBox && installButtons.length) {
  const selectInstallPlatform = os => {
    const target = ['macos', 'linux', 'windows'].includes(os) ? os : 'macos'
    const shell = target === 'windows' ? 'windows' : 'posix'
    for (const button of installButtons) {
      button.setAttribute('aria-pressed', String(button.dataset.installOs === target))
    }
    for (const panel of installPanels) {
      panel.hidden = panel.dataset.installPanel !== target
    }
    for (const block of installShells) {
      block.hidden = block.dataset.installShell !== shell
    }
    for (const note of installNotes) {
      note.hidden = note.dataset.installNote !== target
    }
  }

  installBox.dataset.enhanced = 'true'
  installSection.dataset.installEnhanced = 'true'
  selectInstallPlatform(detectInstallPlatform())

  for (const button of installButtons) {
    button.addEventListener('click', () => {
      selectInstallPlatform(button.dataset.installOs)
    })
  }

  for (const copyButton of installBox.querySelectorAll('[data-copy-cmd]')) {
    let resetTimer = null
    copyButton.addEventListener('click', async () => {
      const box = copyButton.closest('.command-box')
      const codeEl = box && box.querySelector('[data-copy-target]')
      if (!codeEl) return
      const text = codeEl.textContent.trim()
      const copied = await copyInstallCommand(text, codeEl)
      if (resetTimer) clearTimeout(resetTimer)
      if (copied) {
        copyButton.textContent = 'Copied'
        copyButton.dataset.copied = 'true'
        if (copyLive) copyLive.textContent = 'Copied install command.'
      } else {
        copyButton.textContent = 'Selected'
        delete copyButton.dataset.copied
        if (copyLive) copyLive.textContent = 'Selected install command to copy.'
      }
      resetTimer = setTimeout(() => {
        copyButton.textContent = 'Copy'
        delete copyButton.dataset.copied
        resetTimer = null
      }, 1800)
    })
  }
}

const workflowButtons = document.querySelectorAll('[data-workflow-os]')
const workflowPanels = document.querySelectorAll('[data-workflow-panel]')
for (const button of workflowButtons) {
  button.addEventListener('click', () => {
    const os = button.dataset.workflowOs
    for (const other of workflowButtons) other.setAttribute('aria-pressed', String(other === button))
    for (const panel of workflowPanels) panel.hidden = panel.dataset.workflowPanel !== os
  })
}
