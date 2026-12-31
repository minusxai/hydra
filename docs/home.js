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

const workflowButtons = document.querySelectorAll('[data-workflow-os]')
const workflowPanels = document.querySelectorAll('[data-workflow-panel]')
for (const button of workflowButtons) {
  button.addEventListener('click', () => {
    const os = button.dataset.workflowOs
    for (const other of workflowButtons) other.setAttribute('aria-pressed', String(other === button))
    for (const panel of workflowPanels) panel.hidden = panel.dataset.workflowPanel !== os
  })
}
