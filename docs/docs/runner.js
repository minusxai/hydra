// Keep the static POSIX/Linux example usable offline, even without scripting.
const host = document.querySelector('#host')
const os = document.querySelector('#os')
const commands = ['install-cmd', 'hub-cmd', 'worker-cmd', 'workflow-yaml']
const [install, hub, worker, workflow] = commands.map(id => document.getElementById(id))
const defaults = commands.map(id => document.getElementById(id).textContent)
const platforms = {
  linux: ['Linux', 'linux', 'run: uname -sm', 'Linux and the Docker engine architecture'],
  macos: ['macOS', 'macOS', 'run: sw_vers && uname -m', 'the macOS version and arm64'],
  windows: ['Windows', 'windows', 'shell: cmd\n        run: ver', 'the Windows version'],
}

function renderRunner() {
  const win = host.value === 'win'
  const [name, label, step, expected] = platforms[os.value]
  for (const el of document.querySelectorAll('[data-host]')) {
    el.hidden = !el.dataset.host.split(' ').includes(host.value)
  }
  for (const el of document.querySelectorAll('[data-os]')) el.hidden = el.dataset.os !== os.value
  install.textContent = win
    ? 'Invoke-RestMethod https://minusxai.github.io/hydra/install.ps1 | Invoke-Expression'
    : defaults[0]
  hub.textContent = win
    ? defaults[1].replace('mkdir -p -m 700 ~/hydra-local', 'New-Item -ItemType Directory -Force -Path "$HOME/hydra-local" | Out-Null')
    : defaults[1]
  const prefix = win ? '$env:Path = "$HOME\\.hydra\\bin;$env:Path"' : defaults[2].split('\n')[0]
  const join = [prefix, 'cd ~/hydra-local', 'gh auth login', 'hydra setup join HUB_IP']
  if (os.value === 'macos') join.push('hydra tart-setup')
  else join.push('hydra setup runner OWNER/REPO --os ' + os.value, 'hydra worker')
  worker.textContent = join.join('\n')
  workflow.textContent = defaults[3].replace('hydra, linux]', 'hydra, ' + label + ']').replace('run: uname -sm', step)
  document.querySelector('#expected').textContent = expected
  os.setAttribute('title', name)
}

function selectHost(workflowOS = 'linux') {
  const choices = ['linux']
  if (host.value === 'mac') choices.push('macos')
  if (host.value === 'win') choices.push('windows')
  os.replaceChildren(...choices.map(key => new Option(platforms[key][0], key)))
  os.value = workflowOS
  os.disabled = choices.length === 1
  renderRunner()
}
host.addEventListener('change', () => selectHost())
os.addEventListener('change', renderRunner)
function selectPlatform(search) {
  const params = new URLSearchParams(search)
  const requested = params.get('os')
  // Unqualified results index the static Linux example on an Apple Silicon Mac.
  host.value = requested === 'windows' || (!requested && params.get('host') === 'win') ? 'win' : 'mac'
  selectHost(requested === 'windows' || requested === 'macos' ? requested : 'linux')
}
selectPlatform(location.search)
// Following a result within this page can change just the fragment, without a reload.
document.querySelector('#results').addEventListener('click', event => {
  const link = event.target.closest('a')
  if (link && link.pathname === location.pathname) selectPlatform(link.search)
})
