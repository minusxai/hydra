// Illustrative choices for a fixed example fleet. This page never contacts a hub.
const examples = {
  linux: {
    node: 'desktop',
    command: 'npm test',
    requirement: 'Linux, 2 cores',
    decision: 'Desktop picked.',
    reason: 'The test needs two cores. The laptop only has one free, and the desktop has Docker ready.',
  },
  mac: {
    node: 'mac',
    command: 'swift build',
    requirement: 'macOS, Tart guest',
    decision: 'Mac picked.',
    reason: 'The build needs macOS. Only the Mac offers a disposable Tart guest with the required toolchain.',
  },
  files: {
    node: 'laptop',
    command: 'cat greeting',
    requirement: 'Volume, 1 core',
    decision: 'Laptop picked.',
    reason: 'The volume lives on the laptop. Reading this file takes just one core, so the job fits.',
  },
}

const diagram = document.querySelector('.diagram')
const commandEl = document.getElementById('command')
const requirementEl = document.getElementById('requirement')
const captionEl = document.querySelector('.schematic figcaption')
const buttons = document.querySelectorAll('[data-job]')

for (const button of buttons) {
  button.addEventListener('click', () => {
    const example = examples[button.dataset.job]
    if (!example) return
    for (const other of buttons) {
      other.setAttribute('aria-pressed', String(other === button))
    }
    diagram.dataset.active = example.node
    commandEl.textContent = example.command
    if (requirementEl) requirementEl.textContent = example.requirement
    const title = document.createElement('strong')
    title.textContent = example.decision
    captionEl.replaceChildren(title, ' ' + example.reason)
  })
}
