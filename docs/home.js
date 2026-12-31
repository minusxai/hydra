// Illustrative only. GitHub chooses among eligible self-hosted runners.
const stages = {
  queue: ['Waiting', 'GitHub queues the job.', 'The workflow requests the self-hosted and hydra labels. The desktop is listening. If no runner matches, the job waits.'],
  run: ['Running tests', 'GitHub assigns the job.', 'The desktop runs the tests in a Linux container. Follow the logs and see the result in Actions.'],
  replace: ['Fresh runner', 'Hydra replaces the runner.', 'The used container is removed. A new runner listens for the next job, with the same CPU and memory limits.'],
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
