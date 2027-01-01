const $ = id => document.getElementById(id)
const esc = value => String(value ?? '').replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;')
const n = value => Math.round((Number(value)||0)*100)/100
const stamp = time => {
  if(!time)return '—'
  const date=new Date(time),year=date.getFullYear()===new Date().getFullYear()?undefined:'numeric'
  return date.toLocaleString([],{year,month:'short',day:'numeric',hour:'numeric',minute:'2-digit'})
}
const active = j => ['queued','running','cancelling'].includes(j.status)
const empty = text => '<p class="empty">'+esc(text)+'</p>'
const status = value => '<span class="lamp '+esc(value)+'">'+esc(value)+'</span>'
const get = (list,id) => list.find(i=>String(i.id)===String(id))
let state={devices:[],jobs:[],volumes:[],services:[]}, tab='all', logId, removeId, mode
const device = id => get(state.devices,id)
const hostName = id => id==='github'?'GitHub-hosted':device(id)?.name||id
const volumeNode = v => v?.device||v?.node||''
const serviceNode = s => s?.node||s?.device||''
// The hub's reasons name devices by ID.
const named = text => String(text||'').split(' ').map(word=>device(word)?.name||word).join(' ')
const canRun = d => !!d?.online&&!d.inferenceOnly&&!d.linuxError
const target = j => get(state.volumes,j.volume)?.name || hostName(j.device||j.target) || (j.arch?'Auto · '+j.arch:'Auto')
const set = (id,html) => {
  const node=$(id)
  if (node.previous===html) return
  const focus=node.contains(document.activeElement) && document.activeElement.dataset.action
  node.innerHTML=html
  node.previous=html
  if (focus) node.querySelector('[data-action="'+CSS.escape(focus)+'"]')?.focus({preventScroll:true})
}
const gpuName = gpu => gpu==='metal'?'Metal':gpu==='cuda'?'CUDA':gpu
function capabilities(d){
  const {accelerator:a,tart,volumes,transport,cudaDocker}=d.capabilities||{}
  const items=[]
  if(a?.gpu){
    const memory=[a.gpuMemory!=null&&n(a.gpuMemory)+(a.gpu==='metal'?' GiB budget':' GiB total'),
      a.freeGpuMemory!=null&&n(a.freeGpuMemory)+' GiB reported free',d.gpuReserved!=null&&n(d.gpuReserved)+' GiB reserved']
    items.push('<b>'+esc(gpuName(a.gpu))+'</b> '+memory.filter(Boolean).join(' · '))
  }
  if(tart)items.push('<b>macOS VM</b> '+[tart.arch,tart.xcode&&'Xcode '+tart.xcode,d.guest&&n(d.guest.cpu)+' CPU / '+n(d.guest.ram)+' GiB',d.guestBusy&&'In use'].filter(Boolean).map(esc).join(' · '))
  if(cudaDocker)items.push('CUDA containers')
  if(a?.llama){
    items.push('Native llama')
    const names=a.models?.filter(name=>/^[a-z][a-z0-9_-]*:\/[\w.+/-]+\.gguf$/.test(name))
    if(names?.length)items.push('Models · '+names.map(esc).join(', '))
  }
  if(transport)items.push('Private service routing')
  if(Array.isArray(volumes)&&volumes.length)items.push('Named mounts · '+esc(volumes.join(', ')))
  for(const service of state.services||[]){
    if(serviceNode(service)!==d.id)continue
    items.push('<b>'+esc(service.name)+'</b> · '+esc(servicePhase(service))+' · '+serviceLifetime(service))
  }
  return items.length?'<div class="capabilities">'+items.map(item=>'<small>'+item+'</small>').join('')+'</div>':''
}
function requirements(r={}){
  return [r.arch,r.cpu&&n(r.cpu)+' CPU',r.ram&&n(r.ram)+' GiB RAM',r.disk&&n(r.disk)+' GiB disk',
    r.xcode&&'Xcode ≥ '+r.xcode,gpuName(r.gpu),r.gpuMemory&&n(r.gpuMemory)+' GiB GPU'].filter(Boolean)
}
function placement(j,details=false){
  const notes=[]
  if(details){
    if(j.allocation){
      const {mode,options}=j.allocation
      notes.push({only:'One eligible worker',policy:'No history yet · using configured preferences',
        explore:'Exploring workers within 25% of the fastest estimate',estimate:'Lowest estimated completion time'}[mode])
      if(mode==='explore'||mode==='estimate')for(const o of options){
        notes.push([hostName(o.device), (o.cost/1000).toFixed(1)+'s estimated',
          o.samples?o.samples+' observations':'Fleet estimate',o.cache?'Warm cache':'',
          o.failures?o.failures+'% recent infrastructure failure estimate':''].filter(Boolean).join(' · '))
      }
    }
    const os=j.os==='macos'?'macOS VM':j.os==='linux'?'Linux':j.os==='windows'?'Windows':j.os
    const specs=[os,...requirements(j.requires)].filter(Boolean)
    if(specs.length)notes.push(specs.join(' · '))
  }
  for(const [alias,service] of Object.entries(j.services||{})){
    const host=j.serviceDevices?.[alias]||(!service.image?.startsWith('native://')&&j.device)
    if(!details&&!host)continue
    const fields=[host?alias+' on '+hostName(host):alias]
    if(details)fields.push(service.image,...requirements({cpu:1,ram:1,...service.requires}),service.reuse&&'Reuse allowed')
    notes.push(fields.filter(Boolean).join(' · '))
  }
  return notes.map(note=>'<small>'+esc(note)+'</small>').join('')
}
// Why a job's own device keeps it from starting or finishing.
function stalled(j){
  const d=device(j.device)
  if(!d)return ''
  if(!d.online)return d.name+' is offline'
  if(j.repoId||j.lane||j.profile||j.os==='macos'||(j.runner&&j.os==='windows'))return ''
  return d.linuxError?'Containers unavailable on '+d.name:''
}
const failure=j=>[...new Set([j.timedOut&&'Timed out after '+n(j.timedOut)+' minutes',named(j.error)])].filter(Boolean).join(' · ')
function progress(j){
  if(!active(j))return failure(j)&&'<small class="red">'+esc(failure(j))+'</small>'
  if(j.timedOut)return '<small>Over its time limit, stopping</small>'
  if(j.status==='queued'&&j.waiting)return '<small>'+esc(named(j.waiting))+'</small>'
  const why=stalled(j)
  if(why)return '<small>'+esc(j.status==='queued'?'Waiting · '+why:why)+'</small>'
  if(j.status!=='running')return ''
  if(j.leases&&!j.delivered)return '<small>Preparing services</small>'
  if(j.device==='github'){
    const phase=j.hosted?.status?.replaceAll('_',' ')||(j.url?'Run submitted':'Dispatching')
    return '<small>GitHub · '+esc(phase)+'</small>'
  }
  return ''
}
const resources={cpu:'CPU',ram:'RAM',gpu:'GPU memory',disk:'Disk'}
let sortKey,ascending=false,inspectId,inspectResource,previewId,page=0
const stats=items=>'<div class="itemStats">'+items.map(([label,value])=>'<div><strong>'+esc(value)+'</strong><small>'+esc(label)+'</small></div>').join('')+'</div>'
const meter=(used,total)=>'<span class="meter"><i style="width:'+Math.min(100,total?n(100*used/total):0)+'%"></i></span>'
const deviceOS=d=>({darwin:'macOS',win32:'Windows',linux:'Linux'})[d.os]||d.os
const platform=d=>[deviceOS(d),d.arch,d.linux&&d.linux.arch!==d.arch?'Docker '+d.linux.arch:'',d.inferenceOnly?'Inference only':d.exclusive?'In exclusive use':''].filter(Boolean).join(' · ')
function deviceIcon(d){
  const hint=[d.name,d.model].join(' ')
  const icon=/dgx[ -]?spark/i.test(hint)?'spark':/macbook|laptop|notebook/i.test(hint)?'laptop':d.os==='win32'||/desktop|imac/i.test(hint)?'desktop':'server'
  const path={
    spark:'M3 7 9 3h12v13l-6 4H3zM3 7h12v13M15 7l6-4M6 10v7m3-7v7m3-7v7',
    laptop:'M4 16V5h16v11M4 16h16l2 3H2z',
    desktop:'M2 4h20v13H2zM12 17v3m-4 0h8',
    server:'M3 4h18v6H3zM3 14h18v6H3zM6 7h1m-1 10h1'
  }
  return `<svg data-icon="${icon}" width="23" height="23" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" stroke-linecap="round"><path d="${path[icon]}"/></svg>`
}
const legend={persistent:'Persistent services',volumeDisk:'Volumes',job:'Jobs & on-demand services',loan:'Borrowed',idle:'Lendable',hostUse:'Host GPU use',free:'Free'}
const amount=(value,units)=>n(value)+' '+(units==='cores'&&n(value)===1?'core':units)
function allocation(d,key){
  const gpu=d.capabilities?.accelerator
  const total=key==='gpu'?gpu?.gpuMemory:d[key]
  const remaining=key==='gpu'?gpu?.freeGpuMemory:key==='cpu'?d.free:d[key+'Free']
  if(!d.online||!(total>0)||!Number.isFinite(remaining))return null
  const free=Math.min(total,Math.max(0,remaining)),used=total-free
  const units=key==='cpu'?'cores':key==='gpu'?'GiB':'GB'
  let parts
  if(key==='cpu'){
    const idle=n(d.lendable),loan=n(d.borrowed),persistent=Math.max(0,n(d.reserved)-idle-loan)
    parts={persistent,job:Math.max(0,used-idle-loan-persistent),loan,idle,free}
  }else if(key==='gpu'){
    // Reported host use can overlap with reservations. Never subtract both.
    parts={hostUse:used,free}
  }else if(key==='disk'){
    const volumeDisk=Math.min(used,(state.volumes||[]).reduce((sum,v)=>sum+(volumeNode(v)===d.id?n(v.disk):0),0))
    parts={volumeDisk,job:used-volumeDisk,free}
  }else{
    const persistent=Math.min(used,(state.services||[]).reduce((sum,s)=>sum+
      (serviceNode(s)===d.id&&s.lifetime==='persistent'&&s.reserved?n(s.ram):0),0))
    parts={persistent,job:used-persistent,free}
  }
  const detail=Object.entries(parts).filter(([k,v])=>v||k==='free').map(([k,v])=>amount(v,units)+' '+legend[k].toLowerCase()).join(' · ')
  return {total,units,free,parts,detail}
}
function sortFleet(key){
  ascending=sortKey===key&&!ascending
  sortKey=key
  fleet()
}
function resourceCell(d,key,value){
  const label=resources[key],id=esc(d.id)
  if(!value)return '<td><span class="unavailable" aria-label="'+label+' unavailable">—</span></td>'
  const {total,units,free,parts,detail}=value
  const bar=Object.entries(parts).map(([color,v])=>v>0?`<i class="${color}" style="flex:${n(v)}" title="${amount(v,units)} ${esc(legend[color].toLowerCase())}"></i>`:'').join('')
  const hint=Object.entries(parts).filter(([k,v])=>k!=='free'&&v).map(([k,v])=>n(v)+' '+legend[k].toLowerCase()).join(', ')
  const note=key==='gpu'&&d.gpuReserved?' · '+n(d.gpuReserved)+' GiB reserved':''
  return `<td><button class="reading" data-inspect="${id}" data-resource="${key}" data-action="${key}-${id}"
    aria-label="${esc(d.name)} · ${label} · ${n(free)} of ${n(total)} ${units} free${hint?', '+esc(hint):''}${note}">
    <span class="amount"><strong>${n(free)}</strong> / ${n(total)}<span class="desktopOnly"> ${units}${parts.idle?' <b>+'+n(parts.idle)+'</b>':''}</span></span>
    <span class="bar" aria-hidden="true">${bar}</span><span class="breakdown" aria-hidden="true">${esc(detail)}${note}</span>
  </button></td>`
}
function fleet(){
  const keys=Object.keys(resources)
  const rows=state.devices.map(d=>({d,values:Object.fromEntries(keys.map(key=>[key,allocation(d,key)]))}))
  if(sortKey)rows.sort((a,b)=>{
    const x=a.values[sortKey],y=b.values[sortKey]
    return x&&y?(ascending?1:-1)*(x.free-y.free):Number(!x)-Number(!y)
  })
  const online=rows.filter(row=>row.d.online).length
  const headers=keys.map(k=>{
    const order=sortKey===k?(ascending?'ascending':'descending'):'none'
    const units=k==='cpu'?'cores':k==='gpu'?'GiB':'GB'
    const title=k==='gpu'?'GPU<span class="desktopOnly"> memory</span>':resources[k]
    return `<th scope="col" aria-sort="${order}"><button data-sort="${k}" data-action="sort-${k}" aria-label="Sort by free ${resources[k]}">${title} <span aria-hidden="true">${order==='none'?'↕':ascending?'↑':'↓'}</span><span class="mobileOnly">${units}</span></button></th>`
  }).join('')
  const body=rows.map(({d,values})=>{
    const id=esc(d.id)
    return `<tr><th scope="row"><button class="hostRow ${d.online?'':'off'}" aria-describedby="specs-${id}" data-inspect="${id}" data-action="device${id}">
      ${deviceIcon(d)}<span><strong class="lamp">${esc(d.name)}</strong><small>${esc(d.online?platform(d)+(d.linuxError?' · Containers unavailable':''):'Offline · '+stamp(d.seen))}</small></span>
      ${values.cpu?.parts.idle?'<b class="mobileOnly">+'+n(values.cpu.parts.idle)+' lendable</b>':''}</button>
      <div hidden id="specs-${id}">${capabilities(d)}</div></th>${keys.map(k=>resourceCell(d,k,values[k])).join('')}</tr>`
  }).join('')
  set('fleet',`<div class="row">
      <div class="group"><h2>Fleet capacity</h2><small class="lamp ${online?'online':''}">${online} of ${rows.length} online</small></div>
      <small>Free / total &nbsp; <b>+ lendable cores</b></small>
    </div>
    ${body?`<table aria-label="Free capacity by device"><thead><tr><th scope="col">Device</th>${headers}</tr></thead><tbody>${body}</tbody></table>`:'<p>Waiting for devices to connect.</p>'}
    <div class="key">${Object.entries(legend).map(([k,v])=>'<span><i class="'+k+'"></i>'+esc(v)+'</span>').join('')}</div>`)
  if($('inspector').open)inspect()
}
// The listener holds a reservation for its entire lifetime. Only a busy
// listener represents a workflow currently executing on this device.
const standby=j=>j.runner&&active(j)&&j.runnerState!=='busy'
const activeJob=j=>active(j)&&!standby(j)
function jobStatus(j){
  if(!j.runner)return status(j.status)
  const label=!active(j)?(j.status==='succeeded'?'Runner exited':'Runner '+j.status):
    j.runnerState==='idle'?'Listening':j.runnerState==='busy'?'Executing workflow':'Checking runner'
  return '<span class="lamp '+(standby(j)||j.status==='succeeded'?'sub':esc(j.status))+'">'+esc(label)+'</span>'
}
const jobRow=j=>`<button class="listItem" data-log="${esc(j.id)}" data-action="log${esc(j.id)}">
  <span><b>${esc(j.name)}</b><small>${esc(target(j))} · ${stamp(j.started||j.created)}</small></span>${jobStatus(j)}</button>`
function inspect(){
  const d=device(inspectId)
  if(!d){$('inspector').close();return}
  $('inspectorTitle').textContent=d.name
  const jobs=state.jobs.filter(j=>active(j)&&(j.device===d.id||Object.values(j.serviceDevices||{}).includes(d.id)))
  const volumes=(state.volumes||[]).filter(w=>volumeNode(w)===d.id)
  const listeners=jobs.filter(standby)
  const h=d.hardware
  const reading=inspectResource&&allocation(d,inspectResource)
  set('deviceDetails',`<p class="sub">${esc(platform(d))} · ${d.online?'Online':'Last seen '+stamp(d.seen)}</p>
    ${[d.error,d.linuxError].filter(Boolean).map(error=>'<p class="red">'+esc(error)+'</p>').join('')}
    ${h?`<p>${esc(d.model)} · ${n(h.cores)} threads · ${n(h.ram)} GB RAM</p><p class="sub">Host · ${n(h.load)}% CPU · ${n(h.free)} GB free RAM</p>`:''}
    ${inspectResource?`<h3>${resources[inspectResource]}</h3><p>${esc(reading?.detail||'Unavailable')}</p>
    <small>${inspectResource==='gpu'?'Host memory readings can overlap with Hydra reservations.':inspectResource==='cpu'?'Jobs and services include reserved cores for idle listeners.':'Hydra reservations against the device budget.'}</small>`:''}
    <h3>Hydra budget</h3>
    ${stats([['Free cores',n(d.free)+' / '+n(d.cpu)],['Lendable',n(d.lendable)],['Free RAM',n(d.ramFree)+' / '+n(d.ram)+' GB'],['Free disk',n(d.diskFree)+' / '+n(d.disk)+' GB']])}
    <p class="sub">${n(d.reserved)} cores reserved for persistent services · ${n(d.borrowed)} borrowed</p>
    ${capabilities(d)}
    <div class="group">
      <button data-metrics="${esc(d.id)}">Resource history</button>
      ${d.inferenceOnly||!d.online?'':['data-compose="'+esc(d.id)+'">Run job here','data-create="'+esc(d.id)+'">+ Volume'].map(b=>'<button '+(canRun(d)?'':'disabled ')+b+'</button>').join('')}
      ${d.cache||d.storage?'<button data-caches="'+esc(d.id)+'">Storage &amp; caches</button>':''}
      ${(d.profiles||[]).map(p=>`<button data-profile="${esc(p.id)}" data-device="${esc(d.id)}" ${!d.online||d.exclusive?'disabled':''}>${esc(p.name)}</button>`).join('')}
    </div>
    ${volumes.length?'<h3>Volumes</h3>'+volumes.map(volumeRow).join(''):''}
    ${listeners.length?'<h3>GitHub listeners</h3>'+listeners.map(jobRow).join(''):''}
    <h3>Active jobs</h3>${jobs.filter(activeJob).map(jobRow).join('')||empty('No active jobs on this device.')}`)
}
const safeText=(value,max=240)=>{
  if(typeof value!=='string')return ''
  const trimmed=value.trim()
  return trimmed&&trimmed.length<=max&&!/[\u0000-\u001f\u007f]/.test(trimmed)?trimmed:''
}
const safeHost=value=>typeof value==='string'&&
  /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*$/i.test(value)
function safeActionUrl(open,loc=location){
  if(!open||typeof open!=='object')return null
  if(!Number.isInteger(open.port)||open.port<1||open.port>65535)return null
  const scheme=loc?.protocol==='https:'?'https:':loc?.protocol==='http:'?'http:':null
  if(!scheme)return null
  const alias=safeHost(open.aliasHost)?open.aliasHost:''
  const host=loc.port==='8787'&&alias?alias:loc.hostname
  if(!host)return null
  const authority=host.includes(':')&&!host.startsWith('[')?'['+host+']':host
  return scheme+'//'+authority+':'+open.port+'/'
}
function serviceActionMeta(action=state.serviceAction){
  if(!action||typeof action!=='object')return null
  const label=safeText(action.label,80)
  if(!label)return null
  const openLabel=safeText(action.open?.label,80)
  const open=openLabel&&Number.isInteger(action.open?.port)&&action.open.port>=1&&action.open.port<=65535
    ?{label:openLabel,port:action.open.port,aliasHost:safeHost(action.open?.aliasHost)?action.open.aliasHost:undefined}
    :null
  return {
    label,
    title:safeText(action.title,120)||label,
    instructions:safeText(action.instructions,320)||'Copy this one-time token and keep it private.',
    copyLabel:safeText(action.copyLabel,60)||'Copy token',
    open
  }
}
let pairSeq=0,pairReady=false
function clearPairing(){
  pairSeq++
  pairReady=false
  const token=$('pairToken')
  const sel=typeof getSelection==='function'?getSelection():null
  if(sel&&token.firstChild&&sel.containsNode?.(token,true))sel.removeAllRanges()
  token.textContent=''
  token.hidden=true
  const copy=$('copyToken')
  copy.disabled=true
  copy.textContent=serviceActionMeta()?.copyLabel||'Copy token'
  const open=$('pairOpen')
  open.hidden=true
  open.removeAttribute('href')
  open.textContent=''
  $('pairing').querySelector('[role=alert]').textContent=''
}
function syncServiceAction(){
  const meta=serviceActionMeta()
  const button=$('pairService')
  button.hidden=!meta
  button.textContent=meta?meta.label:''
  if(!meta&&$('pairing').open){clearPairing();$('pairing').close()}
}
function openServiceAction(loc=location){
  const meta=serviceActionMeta()
  if(!meta)return Promise.resolve()
  clearPairing()
  const seq=pairSeq
  $('pairTitle').textContent=meta.title
  $('pairInstructions').textContent=meta.instructions
  $('copyToken').textContent=meta.copyLabel
  $('pairToken').hidden=false
  $('pairToken').textContent='Requesting token…'
  const url=safeActionUrl(meta.open,loc)
  if(url&&meta.open?.label){
    $('pairOpen').href=url
    $('pairOpen').textContent=meta.open.label
    $('pairOpen').hidden=false
  }
  show('pairing')
  return api('pair',{}).then(v=>{
    if(seq!==pairSeq||!$('pairing').open)return
    const code=typeof v?.code==='string'&&v.code.trim()?v.code:''
    if(!code)throw Error('Pairing token unavailable')
    pairReady=true
    $('pairToken').hidden=false
    $('pairToken').textContent=code
    $('copyToken').disabled=false
  }).catch(e=>{
    if(seq!==pairSeq||!$('pairing').open)return
    pairReady=false
    $('pairToken').textContent=''
    $('pairToken').hidden=true
    $('copyToken').disabled=true
    $('pairing').querySelector('[role=alert]').textContent=e.message
  })
}
function servicePhase(service){
  if(!device(serviceNode(service))?.online)return 'Host offline'
  return ({pending:'Pending',starting:'Starting',ready:'Ready',stopping:'Stopping'})[service.status]||'Unavailable'
}
const serviceLifetime=s=>s.lifetime==='persistent'?'Persistent':
  'On demand · '+n(s.consumers)+(s.consumers===1?' job':' jobs')
function services(){
  const list=state.services||[]
  $('serviceCount').textContent=list.length
  syncServiceAction()
  set('services',list.map(s=>{
    const node=serviceNode(s)
    const volume=s.volume&&(get(state.volumes||[],s.volume)?.name||s.volume)
    const capacityNote=s.reserved===false?'Awaiting capacity':
      (s.status==='unavailable'||!device(node)?.online)?'Capacity reserved':''
    return `<div class="line">
      <div><b>${esc(s.name)}</b><small>${serviceLifetime(s)}</small></div>
      <div>${esc(hostName(node))}${volume?'<small>Volume · '+esc(volume)+'</small>':''}</div>
      <div>${n(s.cpu)} CPU · ${n(s.ram)} GB RAM${capacityNote?'<small>'+esc(capacityNote)+'</small>':''}</div>
      <span class="lamp ${s.status==='ready'&&device(node)?.online?'ready':''}">${esc(servicePhase(s))}</span>
    </div>`
  }).join('')||empty('No services on this fleet.'))
}
function volumeUse(v){
  const consumers=(state.services||[]).filter(s=>s.volume===v.id).map(s=>s.name||'Service')
  if((state.jobs||[]).some(j=>j.volume===v.id&&active(j)))consumers.push('Job')
  return consumers.join(', ')
}
const volumeStatus=v=>device(volumeNode(v))?.online?v.status:'Host offline'
const volumeRow=v=>`<button class="listItem" data-volumes data-action="volume${esc(v.id)}">
  <span><b>${esc(v.name)}</b><small>${esc(hostName(volumeNode(v)))} · ${esc(volumeStatus(v))}</small></span>
  <span>${n(v.disk)} GB disk</span><span>›</span></button>`
function overview(){
  const running=state.jobs.filter(activeJob)
  $('activeCount').textContent=running.length
  $('volumeCount').textContent=state.volumes.length
  const listeners=state.jobs.filter(standby)
  set('activeRows',(running.slice(0,3).map(jobRow).join('')||empty('No active jobs.'))+
    (listeners.length?'<p class="sub">'+listeners.length+' GitHub listener'+(listeners.length===1?'':'s')+' on standby</p>':''))
  set('volumeRows',state.volumes.slice(0,3).map(volumeRow).join('')||empty('No volumes yet.'))
  const history=(state.workflows||[]).slice(0,32).reverse()
  const selected=get(history,previewId)||history.at(-1)
  $('preview').hidden=!selected
  if(selected){
    const summary=selected.name+' · '+selected.status+' · '+stamp(selected.created)
    $('preview').dataset.flow=selected.id
    $('preview').title=summary
    set('preview','<span><b>'+esc(selected.name)+'</b><small>'+stamp(selected.created)+' · '+selected.jobs.length+' jobs</small></span>'+status(selected.status))
  }
  set('history',history.map(w=>{
    const title=esc(w.name+' · '+w.status+' · '+stamp(w.created))
    return `<button class="${esc(w.status)}" aria-label="${title}" title="${title}" data-flow="${esc(w.id)}" data-action="preview${esc(w.id)}"></button>`
  }).join('')||empty('No workflow runs yet.'))
  for(const button of document.querySelectorAll('#history button'))button.setAttribute('aria-pressed',String(button.dataset.flow===selected?.id))
}
const MiB=2**20,day=86400000
function bytes(value){
  if(!Number.isFinite(value))return '—'
  const index=Math.min(4,Math.max(0,Math.floor(Math.log2(Math.max(value,1))/10)))
  return n(value/1024**index)+' '+['B','KiB','MiB','GiB','TiB'][index]
}
const sizeOf=entries=>entries.reduce((sum,e)=>sum+e.bytes,0)
const rate=(hits,misses)=>hits+misses?Math.round(100*hits/(hits+misses))+'%':'—'
const usage=d=>d.cachePolicy?.budgetBytes??d.cache.budgetBytes
const available=d=>d?.online&&d.cache&&!d.inferenceOnly&&!d.cachePolicy?.pending
const age=time=>{
  const mins=Math.floor((Date.now()-time)/60000)
  return mins<1?'Just now':mins<60?mins+'m ago':mins<1440?Math.floor(mins/60)+'h ago':Math.floor(mins/1440)+'d ago'
}
function results(j){
  return (j.cacheResults||[]).map(r=>{
    const note=['Cache',r.key,({exact:'Exact hit',partial:'Partial hit',miss:'Miss'})[r.hit],r.bytes!=null&&r.hit!=='miss'?bytes(r.bytes)+' restored':'',r.restoreMs!=null?n(r.restoreMs)+' ms':'',r.saved?'Saved':''].filter(Boolean)
    return '<small>'+esc(note.join(' · '))+'</small>'
  }).join('')
}
function caches(){
  const hosts=state.devices.filter(d=>d.cache&&!d.inferenceOnly)
  const entries=hosts.flatMap(d=>d.cache.entries.map(e=>({...e,host:d})))
  const sum=k=>hosts.reduce((total,d)=>total+n(d.cache[k]),0)
  const summary=hosts.length?stats([['Stored',bytes(sizeOf(entries))],['Entries',entries.length],['Hits',sum('hits')],['Hit rate',rate(sum('hits'),sum('misses'))]]):empty('Waiting for a worker with cache support.')
  const budget=hosts.reduce((total,d)=>total+usage(d),0)
  set('cacheSummary',summary+(hosts.length?meter(sizeOf(entries),budget)+'<small>'+bytes(budget)+' budget · '+sum('evictions')+' evictions</small>':''))
  if($('cachesPage').hidden)return
  set('cacheHosts',state.devices.filter(d=>d.cache||d.storage).map(d=>{
    const {storage:s,cache:c,cachePolicy:p}=d
    const disabled=available(d)?'':'disabled'
    const used=c&&sizeOf(c.entries)
    return `<section class="card"><div class="row"><h3>${esc(d.name)}</h3>
      <small>${d.online?(p?.pending?'Cleanup pending':c&&usage(d)!==c.budgetBytes?'Updating budget…':'Online'):'Offline · last known'}</small></div>
      ${c?`<b>${bytes(used)} of ${bytes(usage(d))}</b> · ${usage(d)?c.entries.length+' entries':'Disabled'}
      ${meter(used,usage(d))}
      ${stats([['Hits',n(c.hits)],['Misses',n(c.misses)],['Hit rate',rate(n(c.hits),n(c.misses))],['Evictions',n(c.evictions)]])}
      <div class="group">
        <button data-cache-op="budget" data-device="${esc(d.id)}" data-action="budget${esc(d.id)}" ${disabled}>Edit budget</button>
        <button data-cache-op="clean" data-device="${esc(d.id)}" data-action="clean${esc(d.id)}" ${disabled} ${c.entries.some(e=>!e.busy)?'':'disabled'}>Clear by age…</button>
      </div>
      ${c.error?'<p class="red">'+esc(c.error)+'</p>':''}`:'<small>No workflow cache reported.</small>'}
      ${s?`<p class="sub">Docker · ${bytes(s.imagesBytes)} images · ${bytes(s.buildCacheBytes)} build cache · ${bytes(s.buildReclaimableBytes)} reclaimable</p>
        <small>Read only · Includes other projects · ${stamp(s.sampledAt)}</small>`:''}</section>`
  }).join('')||empty('No worker has reported cache storage yet.'))
  const select=$('cacheDevice'),prior=select.value
  set('cacheDevice','<option value="">All devices</option>'+options(hosts))
  select.value=get(hosts,prior)?prior:''
  const query=$('cacheSearch').value.trim().toLowerCase(),sort=$('cacheSort').value
  const visible=entries.filter(e=>(!select.value||e.host.id===select.value)&&[e.scope,e.key].some(s=>s.toLowerCase().includes(query)))
    .sort((a,b)=>sort==='bytes'?b.bytes-a.bytes:sort==='new'?b.lastUsed-a.lastUsed:a.lastUsed-b.lastUsed)
  $('entryCount').textContent=visible.length
  set('entries',visible.map(e=>`<div class="line">
    <div><b>${esc(e.key)}</b><small>${esc(e.scope)} · ${esc(e.host.name)}</small><small>${esc(e.paths.join(', '))}</small></div>
    <div>${bytes(e.bytes)}<small>${n(e.hits)} hits${e.busy?' · In use':''}</small></div>
    <div title="${stamp(e.lastUsed)}">${age(e.lastUsed)}<small>Last used</small></div>
    <button data-cache-op="entry" data-device="${esc(e.host.id)}" data-entry="${esc(e.id)}" data-action="entry${esc(e.id)}" ${available(e.host)&&!e.busy?'':'disabled'}>Remove…</button>
  </div>`).join('')||empty(entries.length?'No matching entries.':'No files stored yet. Run a workflow with a cache step to populate this list.'))
}
let operation
function manageCache(data){
  const d=device(data.device),type=data.cacheOp
  if(!available(d))return
  const entry=get(d.cache.entries,data.entry)
  if(type==='entry'&&(!entry||entry.busy))return
  operation={id:d.id,type,entry}
  $('manageTitle').textContent=({budget:'Edit cache budget',clean:'Clear by age',entry:'Remove cache entry?'})[type]
  $('cacheTarget').textContent=d.name+(entry?' · '+entry.scope+' · '+entry.key:'')
  $('capacityField').hidden=$('cacheBudget').disabled=type!=='budget'
  $('cacheBudget').value=usage(d)/MiB
  $('ageField').hidden=type!=='clean'
  $('cacheAge').value='30'
  notice()
  show('manage')
}
function notice(){
  const {id,type,entry}=operation,d=device(id)
  if(!available(d)){
    $('cacheSend').disabled=true
    $('cacheNotice').textContent='Worker unavailable. Close and reopen to retry.'
    return
  }
  const days=Number($('cacheAge').value)
  const cutoff=Date.now()-days*day
  const expired=d.cache.entries.filter(e=>!e.busy&&e.lastUsed<cutoff)
  const budget=Number($('cacheBudget').value)*MiB
  const shrink=type==='budget'&&budget<usage(d)
  $('cacheSend').disabled=type==='clean'&&!expired.length
  $('cacheSend').textContent=type==='entry'?'Remove entry':type==='clean'?'Clear '+expired.length+' unused':shrink?'Confirm smaller budget':'Save budget'
  $('cacheNotice').textContent=type==='entry'?'This removes '+bytes(entry.bytes)+'. The next job may have to rebuild these files.':
    type==='clean'?expired.length+' entries · '+bytes(sizeOf(expired))+'. Active entries are protected.':
    'Set 0 to disable caching. Older entries are evicted first to stay within budget.'+(shrink?' Reducing this budget may delete files.':'')
  operation.body=type==='clean'?{before:cutoff}:type==='entry'?{entry:entry.id}:{budgetBytes:budget}
}
$('cacheBudget').oninput=$('cacheAge').onchange=notice
$('cacheForm').onsubmit=e=>{
  e.preventDefault()
  post($('cacheSend'),'cache',{device:operation.id,...operation.body})
}
$('cacheSearch').oninput=$('cacheSort').onchange=$('cacheDevice').onchange=caches
function volumes(){
  const list=state.volumes||[]
  $('volumeTotal').textContent=list.length
  set('volumes',list.map(v=>{
    const inUse=volumeUse(v),node=volumeNode(v)
    return `<div class="line">
      <div><b>${esc(v.name)}</b><small>${esc(hostName(node))} · ${esc(volumeStatus(v))}</small>
        ${v.error?'<small class="red">'+esc(v.error)+'</small>':''}</div>
      <div>${n(v.disk)} GB disk<small>${inUse?'In use · '+esc(inUse):''}</small></div>
      <code>${esc(v.id)}</code>
      <div class="group"><button class="quiet" data-action="delete${esc(v.id)}" data-delete="${esc(v.id)}" ${inUse||['deleting','creating'].includes(v.status)?'disabled':''}>Delete</button>
        <button data-action="run${esc(v.id)}" data-run="${esc(v.id)}" ${v.status==='ready'&&canRun(device(node))?'':'disabled'}>Run job</button></div></div>`
  }).join('')||empty('Create a volume to keep files between jobs.'))
}
// Job and workflow lists share cursor navigation. Keep archive data out of the
// live snapshot so polling never resets a search or drops an older open log.
const duration=ms=>!Number.isFinite(ms)||ms<0?'—':ms<1000?Math.round(ms)+' ms':
  ms<60000?n(ms/1000)+'s':ms<3600000?Math.floor(ms/60000)+'m '+Math.floor(ms/1000%60)+'s':
  Math.floor(ms/3600000)+'h '+Math.floor(ms/60000%60)+'m'
const clock=at=>new Date(at).toLocaleTimeString()
const runnerUptime=j=>(j.ended??(active(j)?Date.now():NaN))-j.started
function historyRows(kind,items){
  const job=kind==='jobs'
  return items.map(r=>{
    // Older compact summaries have no runner field. Prefer the real job when available.
    const live=job&&get(state.jobs,r.id)
    const runner=job&&(live?live.runner:r.runner??/^GitHub runner · [\w-]+\/[\w.-]+$/.test(r.name))
    const context=job?[hostName(r.device),r.executionArch,r.repo]:[r.repo]
    return `<button class="listItem" data-${job?'log':'flow'}="${esc(r.id)}">
      <span><b>${esc(r.name||r.key||r.id)}</b><small>${esc([stamp(r.created),...context].filter(Boolean).join(' · '))}</small></span>
      <small>${runner?'Runner uptime · ':''}${duration(runner?runnerUptime(r):r.ended-(r.started||r.created))}</small>${runner?jobStatus(live||{...r,runner}):status(r.status)}<span aria-hidden="true">›</span></button>`
  }).join('')
}
const percent=value=>n(value)+'%'
const metricFields=[
  ['cpuPct','CPU',percent],['memoryBytes','RAM',bytes],['gpuPct','GPU',percent],['gpuMemoryBytes','GPU memory',bytes],
  ['readBytes','Disk read',bytes],['writeBytes','Disk written',bytes],['rxBytes','Received',bytes],['txBytes','Sent',bytes],
  ['diskFreeBytes','Free disk',bytes],['diskTotalBytes','Total disk',bytes],['memoryTotalBytes','Total RAM',bytes],['gpuTotalBytes','Total GPU memory',bytes],
  ['limit','CPU ceiling'],['cpu','CPU budget'],['ram','RAM budget (GB)'],['disk','Disk budget (GB)'],
  ['lendable','Lendable cores'],['serviceCpu','Service cores'],['freeGiB','Host RAM free (GiB)'],['freeGpuGiB','GPU free (GiB)'],
  ['used','Used cores'],['free','Free cores'],['reserved','Reserved cores'],['borrowed','Borrowed cores'],
  ['ramFree','Free RAM (GB)'],['diskFree','Free disk budget (GB)'],['gpuReserved','Reserved GPU (GiB)'],
  ['cacheBytes','Caches',bytes],['cacheHits','Hits'],['cacheMisses','Misses'],['cacheEvictions','Evictions'],
  ['imagesBytes','Docker images',bytes],['buildCacheBytes','Build cache',bytes],['buildReclaimableBytes','Reclaimable',bytes]
]
function measurementRows(items){
  const fields=metricFields.filter(([key])=>items.some(row=>Number.isFinite(row[key])))
  if(!fields.length)return empty('No resource readings in this period.')
  const graphs=fields.slice(0,4).map(([key,label,format=n])=>{
    const peak=Math.max(...items.map(row=>row[key]??0))
    const bars=items.slice().reverse().map(row=>Number.isFinite(row[key])?
      '<i title="'+esc(clock(row.at)+' · '+format(row[key]))+'" style="height:'+n(100*row[key]/(peak||1))+'%"></i>':'<i></i>').join('')
    return '<div><small>'+label+' · peak '+format(peak)+'</small><div class="samples">'+bars+'</div></div>'
  }).join('')
  const rows=items.map(row=>'<tr><th scope="row">'+clock(row.at)+'</th>'+fields.map(([key,,format=n])=>
    '<td>'+(Number.isFinite(row[key])?format(row[key]):'—')+'</td>').join('')+'</tr>').join('')
  return '<p class="sub">'+stamp(items.at(-1).at)+' – '+stamp(items[0].at)+'</p><div class="charts">'+graphs+'</div>'+
    '<div class="readings" tabindex="0"><table><thead><tr><th>Time</th>'+fields.map(([,title])=>'<th>'+title+'</th>').join('')+
    '</tr></thead><tbody>'+rows+'</tbody></table></div>'
}
function historyDialog(prefix,measurements){
  const node=suffix=>$(prefix+suffix)
  let params,cursors,sequence=0,next,timer
  async function load(){
    const token=++sequence
    node('Newer').disabled=node('Older').disabled=true
    node('Info').textContent='Loading…'
    try{
      const data=await api('history',{...params,before:cursors.at(-1)})
      if(token!==sequence)return
      next=data.next
      const count=data.items.length
      set(prefix+'Rows',count?(measurements?measurementRows(data.items):historyRows(params.kind,data.items)):
        empty(params.q?'No matching runs.':measurements?'No measurements were recorded.':'No runs yet.'))
      node('Rows').scrollTop=0
      node('Info').textContent='Page '+cursors.length+' · '+count+(measurements?' samples':' runs')
      node('Newer').disabled=cursors.length===1
      node('Older').disabled=next==null
    }catch(e){
      if(token!==sequence)return
      node('Info').textContent='History unavailable'
      set(prefix+'Rows',empty(e.message)+'<button data-retry="'+prefix+'">Retry</button>')
      node('Newer').disabled=cursors.length===1
    }
  }
  node('Newer').onclick=()=>{cursors.pop();return load()}
  node('Older').onclick=()=>{cursors.push(next);return load()}
  node('Rows').onclick=e=>{if(e.target.closest('[data-retry]'))load()}
  node('').onclose=()=>{sequence++;requestId++;clearTimeout(timer)}
  if(!measurements)$('archiveQuery').oninput=()=>{
    clearTimeout(timer);sequence++
    node('Newer').disabled=node('Older').disabled=true
    params.q=$('archiveQuery').value.trim()
    cursors=[undefined]
    timer=setTimeout(load,220)
  }
  return (kind,id,title)=>{
    params={kind,id};cursors=[undefined]
    node('Title').textContent=title
    set(prefix+'Rows','')
    if(!measurements)$('archiveQuery').value=''
    node('').showModal()
    return load()
  }
}
const openArchive=historyDialog('archive',false),openMeasurements=historyDialog('measurements',true)

function jobMetrics(j){
  const t=j.telemetry||{}
  const timings=[['Queued',j.started-j.created],[j.runner?'Runner uptime':'Assignment to finish',j.runner?runnerUptime(j):j.ended-j.started]]
  const prediction=j.allocation?.options?.find(o=>o.device===j.device)
  if(prediction&&(prediction.samples||['estimate','explore'].includes(j.allocation.mode)))timings.push(['Estimated',prediction.cost])
  const values=timings.filter(([,v])=>Number.isFinite(v)&&v>=0).map(([key,v])=>[key,duration(v)])
  if(Number.isFinite(t.peakCpuPct))values.push(['Peak CPU',percent(t.peakCpuPct)])
  if(Number.isFinite(t.peakMemoryBytes))values.push(['Peak RAM',bytes(t.peakMemoryBytes)])
  const phases=[['preflightMs','Preflight'],['downloadMs','Downloads'],['stagingMs','Source'],['servicesMs','Services'],
    ['cacheRestoreMs','Cache restore'],['createMs','Container setup'],['executionMs',j.runner?'Runner process':'Execution'],['cacheSaveMs','Cache save'],['cleanupMs','Cleanup']]
  const measured=phases.filter(([key])=>Number.isFinite(t[key])).map(([key,label])=>label+' '+duration(t[key]))
  const events=(j.events||[]).map(event=>'<li>'+esc([clock(event.at),event.status,event.phase,hostName(event.device),event.reason].filter(Boolean).join(' · '))+'</li>').join('')
  return (values.length?stats(values):'')+(measured.length?'<p class="sub">'+measured.join(' · ')+'</p>':'')+
    (events?'<details><summary>Job timeline</summary><ol>'+events+'</ol></details>':'')+
    (j.samples?.length||t.samples?'<button data-samples="'+esc(j.id)+'">Resource history</button>':'')
}

let workflowId, allWorkflows=false,workflowRecord,logRecord

function workflows(){
  const runs=state.workflows||[]
  const ready=state.devices.filter(d=>canRun(d)&&d.workflowVersion===1)
  $('newWorkflow').disabled=false
  $('hostedHint').hidden=!state.hostedEnabled
  const destinations=ready.map(d=>d.name)
  if(state.hostedEnabled)destinations.push('GitHub-hosted fallback')
  $('workflowHint').textContent=destinations.length
    ?'Workflow destinations · '+destinations.join(', ')
    :'No workflow device is ready. Check the fleet or open Setup to connect an updated client.'
  $('workflowCount').textContent=runs.length
  const byId=new Map(state.jobs.map(j=>[j.id,j]))
  const members=w=>w.jobs.map(id=>byId.get(id)).filter(Boolean)
  const visible=runs.filter((w,i)=>allWorkflows||i<10||active(w))
  const more=$('workflowHistory')
  more.hidden=!runs.some((w,i)=>i>=10&&!active(w))
  more.textContent=allWorkflows?'Show fewer runs':'Show '+runs.length+' recent runs'
  more.setAttribute('aria-expanded',String(allWorkflows))
  set('workflows',visible.map(w=>{
    const finished=members(w).filter(j=>!active(j)).length
    return `<div class="line">
      <div><b>${esc(w.name)}</b><small>${stamp(w.created)}</small></div>
      <div>${status(w.status)}</div>
      <div>${finished} / ${w.jobs.length} jobs finished<div class="meter"><i style="width:${100*finished/Math.max(1,w.jobs.length)}%"></i></div></div>
      <button data-action="flow${esc(w.id)}" data-flow="${esc(w.id)}">View jobs</button></div>`
  }).join('')||empty('Try a sample workflow or paste your own YAML.'))
  if(!$('workflowRun').open)return
  const w=get(runs,workflowId)||workflowRecord?.item
  if(!w){$('workflowRun').close();return}
  $('workflowTitle').textContent=w.name
  set('workflowMeta',status(w.status)+' · Submitted '+stamp(w.created)+(w.ended?' · Ended '+stamp(w.ended):''))
  const jobs=get(runs,workflowId)?members(w):workflowRecord.jobs, passed=new Set(jobs.filter(j=>j.status==='succeeded').map(j=>j.key))
  set('workflowJobs',jobs.map(j=>{
    const waiting=(j.needs||[]).filter(key=>!passed.has(key))
    const note=j.repoId&&j.started?'Queued for '+Math.round((j.started-j.created)/1000)+'s':j.status==='queued'?(waiting.length?'Waiting for '+waiting.join(', '):named(j.waiting)||'Waiting for capacity')
      :j.needs?.length?'Needs '+j.needs.join(', '):'Independent'
    return `<div class="line">
      <div><b>${esc(j.key)}</b>${j.name!==j.key?'<small>'+esc(j.name)+'</small>':''}<small>${esc(note)}</small></div>
      <div>${status(j.status)}${j.status==='queued'?'':progress(j)}<small>${esc(target(j))}${j.executionArch?' · '+esc(j.executionArch):''}</small>${Object.entries(j.rejected||{}).map(([id,why])=>'<small>'+esc(hostName(id)+' — '+why)+'</small>').join('')}${placement(j)}${results(j)}</div>
      <button data-action="log${esc(j.id)}" data-log="${esc(j.id)}">View log</button></div>`
  }).join('')||empty('No checks apply to this change.'))
  $('stopWorkflow').hidden=!active(w)||w.status==='cancelling'
}
let requestId=0
async function openRecord(kind,id){
  const seq=++requestId
  const job=kind==='jobs',live=get(state[kind]||[],id)
  const dialog=job?'logs':'workflowRun'
  const alert=$('workflowRun').open?$('workflowRun').querySelector('[role=alert]'):$('archive').open?$('archiveInfo'):$('error')
  let detail
  if(!live||job&&!active(live)){
    try{
      detail=await api('history',{kind,id})
      if(!detail?.item)throw Error('Run unavailable.')
    }catch(e){
      if(!live||job&&live.log===undefined){if(seq===requestId)alert.textContent=e.message;return}
    }
    if(seq!==requestId)return
  }
  if(job){logId=id;logRecord=detail?.item||live}
  else{workflowId=id;workflowRecord=detail||{item:live,jobs:state.jobs.filter(j=>j.workflow===id)}}
  show(dialog)
  if(job){showLog();$('output').scrollTop=$('output').scrollHeight}
  else workflows()
}
const openWorkflow=id=>openRecord('workflows',id)
$('workflowHistory').onclick=()=>{allWorkflows=!allWorkflows;workflows()}
$('quickFlow').onclick=$('newWorkflow').onclick=()=>{$('hostedHint').hidden=!state.hostedEnabled;show('workflowEditor')}
$('workflowForm').onsubmit=async e=>{
  e.preventDefault()
  const button=$('submitWorkflow'), editor=$('workflowEditor'), alert=editor.querySelector('[role=alert]')
  button.disabled=true
  alert.textContent=''
  try{
    const run=await api('workflow',{source:$('workflowSource').value})
    await refresh()
    if(editor.open){
      editor.close()
      if(get(state.workflows||[],run.id))openWorkflow(run.id)
    }
  }catch(e){alert.textContent=e.message}
  finally{button.disabled=false}
}
$('stopWorkflow').onclick=()=>post($('stopWorkflow'),'cancelworkflow',{id:workflowId})
let linkedWorkflow=location.hash.match(/^#workflow-([a-f0-9-]{36})$/)?.[1]
let linkedLog=location.hash.match(/^#job-([a-f0-9-]{36})$/)?.[1]
function jobs() {
  const query=($('jobQuery').value||'').trim().toLowerCase()
  const matches=state.jobs.filter(j=>(tab==='all'||activeJob(j)===(tab==='active'))&&
    (!query||[j.name,target(j),hostName(j.device),j.status].some(v=>String(v).toLowerCase().includes(query))))
  const limit=15
  page=Math.max(0,Math.min(page,Math.ceil(matches.length/limit)-1))
  const rows=matches.slice(page*limit,(page+1)*limit)
  $('pager').hidden=matches.length<=limit
  $('prevPage').disabled=!page
  $('nextPage').disabled=(page+1)*limit>=matches.length
  $('pageInfo').textContent=(page*limit+1)+'–'+Math.min((page+1)*limit,matches.length)+' of '+matches.length
  $('tabs').querySelector('[data-tab=active]').textContent='Active ('+state.jobs.filter(activeJob).length+')'
  set('jobs',rows.map(j=>`<div class="line">
    <div><b>${esc(j.name)}</b><small>${stamp(j.created)}</small></div>
    <div>${jobStatus(j)}${progress(j)}${standby(j)?'<small>Capacity reserved</small>':''}<small>${j.exit!=null?'Exit '+esc(j.exit):''}</small></div>
    <div>${esc(target(j))}<small>${n(j.limit??j.cpu)}${j.limit!=null&&j.limit<j.cpu?' / '+n(j.cpu):''} cores · ${n(j.ram)} GB RAM${j.borrowed?' · '+n(j.borrowed)+' borrowed':''}</small>${placement(j)}</div>
    <button data-action="log${esc(j.id)}" data-log="${esc(j.id)}">View log</button></div>`).join('')||empty(query?'No matching jobs.':tab==='active'?'No active jobs.':'Run a command in a volume or a temporary environment.'))
  if(linkedLog){
    openRecord('jobs',linkedLog);linkedLog=null
  }
  if ($('logs').open) showLog()
}
function showLog(){
  const live=get(state.jobs,logId)
  const j=logRecord&&!active(logRecord)?logRecord:live||logRecord
  if(live&&logRecord&&active(logRecord)){
    logRecord=live
    if(!active(live)){
      const seq=requestId
      api('history',{kind:'jobs',id:live.id}).then(({item})=>{
        if(seq===requestId&&item&&$('logs').open){logRecord=item;showLog()}
      }).catch(()=>{})
    }
  }
  if (!j) { $('logs').close();return }
  $('logTitle').textContent=j.name
  const run=j.workflow&&(get(state.workflows||[],j.workflow)||(j.workflow===workflowRecord?.item.id?workflowRecord.item:null))
  set('meta',`<p>${jobStatus(j)} · ${esc(j.workflow?target(j):device(j.device)?.name||j.device||'Auto')}${j.volume?' / '+esc(target(j)):''} · ${j.attempt?'Attempt '+n(j.attempt):active(j)?'Awaiting assignment':'Never started'}</p>
    ${progress(j)}
    ${j.device==='github'&&j.url?.startsWith('https://github.com/')?'<p><a target="_blank" rel="noopener noreferrer" href="'+esc(j.url)+'">View GitHub logs</a></p>':''}
    ${run?'<p class="sub">'+esc(run.name)+' · '+esc(j.key)+(j.needs?.length?' · Needs '+esc(j.needs.join(', ')):'')+'</p>':''}
    ${placement(j,true)}${results(j)}
    <p class="sub">Submitted ${stamp(j.created)}${j.started?' · Started '+stamp(j.started):''}${j.ended?' · Ended '+stamp(j.ended):''}${j.exit!=null?' · Exit '+esc(j.exit):''}</p>
    ${j.runner?'<p class="sub">Runner uptime includes waiting for GitHub. The exit status belongs to the runner process. See GitHub Actions for CI duration and results.</p>':''}
    ${jobMetrics(j)}`)
  $('command').hidden=!j.command
  $('command').textContent=j.command||''
  const out=$('output'), latest=j.log||(active(j)?'No output yet.':'No output recorded.')
  if (out.textContent!==latest) {
    const follow=out.scrollHeight-out.scrollTop-out.clientHeight<25
    out.textContent=latest
    if(follow)out.scrollTop=out.scrollHeight
  }
  $('stop').hidden=!!j.profile||!active(j)||j.status==='cancelling'
}
function ci(){
  $('ci').hidden=!state.ci
  if (!state.ci) return
  $('seen').textContent='GitHub Actions · Read only · '+stamp(state.ciSeen)
  set('runs',state.ci.map(run=>{
    const url=String(run.url)
    const name=esc(run.name)
    const link=url.startsWith('https://github.com/')?`<a target="_blank" rel="noopener noreferrer" href="${esc(url)}">${name}</a>`:name
    return `<div class="line"><div>${link}</div><div>${esc(run.status)}</div><div>${esc(run.placement)}</div><small>${stamp(run.created)}${run.duration!=null?' · '+n(run.duration)+'s':''}</small></div>`
  }).join('')||empty('No recent workflow runs.'))
}
const defaultPrep=$('prepVpn').textContent
const defaultHubDesc=$('hubDesc').textContent
const defaultDiscoverDesc=$('discoverDesc').innerHTML
const defaultAllowDesc=$('allowDesc').innerHTML
const defaultPackClientMsg=$('packClientMsg').textContent
const defaultClientDesc=$('clientDesc').innerHTML
function connections(){
  const netbird=state.networkProvider==='netbird'
  const wireguard=state.networkProvider==='wireguard'
  const keyed=netbird||wireguard
  const hubIface=validIface(state.networkInterface)?state.networkInterface:''
  const clientIface=$('clientInterface').value.trim()
  const ifaceOk=validIface(clientIface)
  $('keyField').hidden=!keyed
  $('keyLabel').textContent=wireguard?'New device’s verified WireGuard public key':'New device’s verified NetBird public key'
  $('interfaceField').hidden=$('interfaceHint').hidden=$('clientCliNote').hidden=!wireguard
  $('interfaceError').hidden=!wireguard||!clientIface||ifaceOk
  $('interfaceError').textContent=wireguard&&clientIface&&!ifaceOk
    ?'Use 1–63 ASCII characters: start with a letter or digit, followed by letters, digits, ., _ or - (not all or interfaces).'
    :''
  $('interfaceHint').textContent='Enter the interface on the new device, such as wg0 or utun3. It can differ from the hub’s interface.'
  $('peerAddress').placeholder=wireguard?'10.x.x.x, 172.16.x.x, 192.168.x.x, or 100.64.x.x':'100.x.x.x'
  $('hubDesc').textContent=wireguard
    ?'Build and stage the current source. The v0.4.1 downloads lack direct WireGuard support. Run setup in a private directory, then review config-hub.json.'
    :defaultHubDesc
  $('hubInit').textContent=wireguard
    ?'hydra setup hub --provider wireguard --interface '+shQuote(hubIface||'wg0')
    :'hydra setup hub'+(netbird?' --provider netbird':'')
  $('discoverDesc').innerHTML=wireguard
    ?'<b>On the new device</b> check the interface’s public key and private IPv4 address. Skip approval if already enrolled.'
    :defaultDiscoverDesc
  $('allowDesc').innerHTML=wireguard
    ?'<b>On the hub</b> verify the peer’s public key and /32 in AllowedIPs. Run this command beside config-hub.json, review the budget and restart the hub.'
    :defaultAllowDesc
  $('packClientMsg').textContent=wireguard
    ?'Stage current source builds using scripts/pack-client.sh. The v0.4.1 bundle is incompatible.'
    :defaultPackClientMsg
  $('clientDesc').innerHTML=wireguard
    ?'<b>On the approved device</b> verify the hub’s tunnel address and public key. Confirm the staged binaries support WireGuard. Run in a fresh directory to start the worker at login.'
    :defaultClientDesc
  $('clientCliNote').textContent=wireguard
    ?'Never run Hydra as root. If wg requires elevated access, add --cli PATH to the install command, using a restricted read-only wrapper.'
    :''
  $('peerAddress').oninput()
  $('prepVpn').textContent=wireguard
    ?'Start Linux Docker and a dedicated tunnel. Set one private IPv4 /32 per peer and restrict TCP 8787 to the tunnel. Use --cli PATH for a restricted wrapper. Build from source for WireGuard (unavailable in v0.4.1).'
    :netbird?'Start Docker with Linux containers and connect NetBird. Verify both public keys on the devices before enrollment.'
    :defaultPrep
  const ip=keyed?state.hubIP:(tailIP(state.hubIP)?state.hubIP:location.hostname)
  let win=false
  if(keyed ? privateV4(ip)&&validKey(state.hubKey) : tailIP(ip)){
    const platforms={'darwin-arm64':'Mac · Apple silicon','darwin-x64':'Mac · Intel','win32-x64':'Windows · x64','linux-arm64':'Linux · ARM64','linux-x64':'Linux · x64'}
    const targets=(state.clientTargets||[]).filter(t=>Object.hasOwn(platforms,t))
    const select=$('clientPlatform'),previous=select.value
    set('clientPlatform',targets.map(t=>'<option value="'+t+'">'+platforms[t]+'</option>').join(''))
    if(targets.includes(previous))select.value=previous
    select.onchange=connections
    win=select.value==='win32-x64'
    const url='http://'+ip+':8787/hydra-client/'+select.value
    const exe=win?'.\\hydra.exe':'./hydra'
    const providerArgs=wireguard
      ?' --provider wireguard --interface '+shQuote(clientIface,win)+' --key '+shQuote(state.hubKey,win)
      :netbird?' --provider netbird --key '+shQuote(state.hubKey,win):''
    const install=exe+' client install '+ip+providerArgs
    // Windows PowerShell can report success on a truncated download.
    if(!targets.length){
      $('joinCmd').textContent=wireguard?'No current-source builds available':'No builds available'
      $('joinCmd').nextElementSibling.disabled=true
    }else if(wireguard&&!ifaceOk){
      $('joinCmd').textContent=clientIface?'Enter a valid WireGuard interface name':'Enter the new device’s WireGuard interface name'
      $('joinCmd').nextElementSibling.disabled=true
    }else{
      $('joinCmd').textContent=win
        ?'curl.exe -fsSL --max-redirs 0 '+url+' -o hydra.exe; if ($LASTEXITCODE -eq 0) { '+install+' }'
        :'curl -fsS '+url+' -o hydra && chmod 700 hydra && '+install
      $('joinCmd').nextElementSibling.disabled=false
    }
    $('statusCmd').textContent=exe+' client status '+ip
    $('packClient').hidden=!!targets.length
    $('statusCmd').nextElementSibling.disabled=!targets.length
    document.querySelector('#setup .url').textContent=location.origin
  }else{
    $('packClient').hidden=true
    for(const id of ['joinCmd','statusCmd']){
      $(id).textContent='Verify the hub address and identity'
      $(id).nextElementSibling.disabled=true
    }
  }
  $('vpnStatus').textContent=wireguard
    ?(ifaceOk?'wg show '+shQuote(clientIface,win)+' public-key':'wg show <client-interface> public-key')
    :netbird?'netbird status --json':'tailscale ip -4'
  $('vpnStatus').nextElementSibling.disabled=wireguard&&!ifaceOk
  const live=$('sync').textContent==='Live'
  const total=state.devices.length, online=state.devices.filter(d=>d.online).length
  $('hubStatus').textContent=live?'Hub connected · '+online+' of '+total+' devices online':'Hub unavailable · last known state'
  set('peerStatus',state.devices.map(d=>'<span class="lamp '+(d.online?'good':'sub')+'">'+esc(d.name)+(d.online?' online':' offline')+'</span>').join('')||'No devices reporting')
  $('ciStatus').textContent=state.ciSeen?'GitHub Actions last observed '+stamp(state.ciSeen):'No GitHub Actions data received'
}
const tailIP=ip=>/^100[.](?:6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])(?:[.](?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])){2}$/.test(ip)
$('hubLocation').textContent=location.host
const validKey=k=>typeof k==='string' && /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/.test(k) && !/^A{43}=$/.test(k)
const privateV4=ip=>{
  if(typeof ip!=='string'||!/^(?:0|[1-9]\d{0,2})(?:\.(?:0|[1-9]\d{0,2})){3}$/.test(ip))return false
  const [a,b,c,d]=ip.split('.').map(Number)
  if(a>255||b>255||c>255||d>255)return false
  return a===10||(a===172&&b>=16&&b<=31)||(a===192&&b===168)||(a===100&&b>=64&&b<=127)
}
const validIface=name=>typeof name==='string' && /^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$/.test(name) && name!=='all' && name!=='interfaces'
const shQuote=(value,win=false)=>win
  ?"'"+String(value).replaceAll("'","''")+"'"
  :"'"+String(value).replaceAll("'","'\\''")+"'"
$('clientInterface').oninput=connections
$('peerKey').oninput=$('peerAddress').oninput=()=>{
  const ip=$('peerAddress').value.trim(),key=$('peerKey').value.trim()
  const keyed=state.networkProvider==='netbird'||state.networkProvider==='wireguard'
  const valid=keyed?privateV4(ip)&&validKey(key):tailIP(ip)
  $('allowCmd').textContent='hydra setup allow '+(valid?ip:'<device-ip>')+(keyed?' --key '+(valid?shQuote(key):'<verified-key>'):'')
  $('allowCmd').nextElementSibling.disabled=!valid
}
for (const code of document.querySelectorAll('#setup code:not(.url)')){
  const row=document.createElement('div'),copy=document.createElement('button')
  row.className='instruction'
  copy.textContent='Copy'
  copy.disabled=['allowCmd','joinCmd','statusCmd'].includes(code.id)
  code.replaceWith(row)
  row.append(code,copy)
  copy.onclick=()=>{
    const range=document.createRange(),selection=getSelection()
    range.selectNodeContents(code)
    selection.removeAllRanges()
    selection.addRange(range)
    copy.textContent=document.execCommand('copy')?'Copied':'Selected'
    setTimeout(()=>copy.textContent='Copy',1500)
  }
}
$('setupButton').onclick=()=>{
  connections()
  $('setup').showModal()
  $('setup').scrollTop=0
}
const form=$('form'), field=form.elements
function options(list) {
  return list.map(i=>'<option value="'+esc(i.id)+'">'+esc(i.name)+'</option>').join('')
}
function hint(){
  const v=get(state.volumes||[],field.volume.value)
  const d=device(v?volumeNode(v):field.device.value)
  $('deviceLabel').hidden=!!v
  $('hint').textContent=!d?'Auto chooses one eligible device with enough capacity.':
    mode==='volume'?n(d.diskFree)+' GB disk unreserved':
    (v?(d.name||volumeNode(v))+' · ':'')+amount(d.free,'cores')+' free · '+n(d.lendable)+' lendable · '+n(d.ramFree)+' GB RAM free'
  $('context').textContent=mode==='volume'?'Files in /work persist across jobs. The disk reservation is a scheduling budget.':
    'Trusted commands only. Linux, Node 22, /work, no outbound network. '+(v?'Jobs on this volume run one at a time.':'Temporary files are discarded.')
}
function compose(modeName,id=''){
  mode=modeName
  const create=mode==='volume'
  form.reset()
  field.volume.innerHTML='<option value="">Temporary environment</option>'+options((state.volumes||[]).filter(w=>w.status==='ready'&&canRun(device(volumeNode(w)))))
  field.volume.value=id
  field.device.innerHTML=(create?'':'<option value="">Auto</option>')+options(state.devices.filter(canRun))
  $('pick').hidden=$('shell').hidden=create
  $('diskLabel').hidden=!create
  $('fields').hidden=field.cpu.disabled=field.ram.disabled=create
  field.disk.disabled=!create
  field.command.required=!create
  $('formTitle').textContent=create?'New volume':'Run a job'
  $('send').textContent=create?'Create volume':'Run job'
  hint()
  show('create')
}
function show(id){
  $(id).querySelector('[role=alert]').textContent=''
  $(id).showModal()
}
async function api(path, body){
  const options={headers:{'X-Hydra':'1'}, cache:'no-store',signal:AbortSignal.timeout(15000)}
  if(body){
    options.method='POST'
    options.headers['Content-Type']='application/json'
    options.body=JSON.stringify(body)
  }
  const response=await fetch('/api/'+path,options)
  const data=await response.json().catch(()=>null)
  if(!response.ok) throw Error(data?.error||'Request failed ('+response.status+')')
  return data
}
let revision=0
async function refresh(){
  const seq=++revision
  try{
    const next=await api('overview')
    if(seq!==revision)return
    if(!next?.devices) throw Error('Invalid hub response')
    state=next
  }catch(e){
    if(seq!==revision)return
    $('sync').textContent='Disconnected'
    $('sync').className='red'
    if($('setup').open)connections()
    $('error').textContent=e.message+'. Showing last known data. Retrying…'
    return
  }
  $('sync').textContent='Live'
  $('sync').className='good'
  $('error').textContent=''
  // The hub answered. A failure from here on is this page's own.
  try{
    render()
    if(linkedWorkflow){openWorkflow(linkedWorkflow);linkedWorkflow=null}
    if($('setup').open)connections()
  }catch(e){
    console.error(e)
    $('error').textContent='Could not show the latest data: '+e.message
  }
}
async function post(button,path,data){
  const dialog=button.closest('dialog')
  button.disabled=true
  try{
    await api(path,data)
    dialog.close()
    if(path==='jobs'){$('jobQuery').value='';filter('all');location.hash='jobs'}
    if(path==='volumes')location.hash='volumes'
    await refresh()
  }catch(e){
    dialog.querySelector('[role=alert]').textContent=e.message
  }finally{button.disabled=false}
}
function filter(value){
  page=0;tab=value
  for(const b of $('tabs').children)b.setAttribute('aria-pressed',String(b.dataset.tab===tab))
  jobs()
}
function render(){
  const section=location.hash.slice(1)
  const view=['services','volumes','workflows','jobs','caches'].includes(section)?section:'overview'
  for(const link of document.querySelectorAll('nav a')){
    const chosen=link.hash==='#'+view
    $(link.hash==='#overview'?'overview':link.hash.slice(1)+'Page').hidden=!chosen
    if(chosen)link.setAttribute('aria-current','page')
    else link.removeAttribute('aria-current')
  }
  if(view==='overview'||$('inspector').open){fleet();overview()}
  if(view==='services')services()
  else syncServiceAction()
  if(view==='volumes')volumes()
  if(view==='workflows'||$('workflowRun').open){workflows();ci()}
  if(view==='jobs'||$('logs').open||linkedLog)jobs()
  caches()
  $('launch').disabled=false
  $('quickVolume').disabled=$('add').disabled=!state.devices.some(canRun)
}
function previewRun(e){
  const id=e.target.closest('button')?.dataset.flow
  if(!id||id===previewId)return
  previewId=id;overview()
}
$('history').onmouseover=$('history').onfocusin=previewRun
$('jobQuery').oninput=()=>{page=0;jobs()}
$('prevPage').onclick=()=>{page--;jobs();$('jobQuery').focus()}
$('nextPage').onclick=()=>{page++;jobs();$('jobQuery').focus()}
for(const link of document.querySelectorAll('a[href="#jobs"]'))link.onclick=()=>{$('jobQuery').value='';filter(link.dataset.filter||'all')}
if(typeof window!=='undefined'){
  window.addEventListener('hashchange',()=>{if($('pairing').open)$('pairing').close();render();window.scrollTo(0,0)})
  window.addEventListener('pagehide',clearPairing)
}
field.volume.onchange=field.device.onchange=hint
form.onsubmit=e=>{
  e.preventDefault()
  const {name,device,cpu,ram,disk,command,volume}=field
  const v=get(state.volumes||[],volume.value)
  const common={name:name.value.trim(),device:(v&&volumeNode(v))||device.value}
  if(mode==='volume')return post($('send'),'volumes',{...common,disk:Number(disk.value)})
  return post($('send'),'jobs',{...common,cpu:Number(cpu.value),ram:Number(ram.value),command:command.value,volume:volume.value||undefined})
}
$('add').onclick=()=>compose('volume')
$('launch').onclick=()=>compose('job')
$('stop').onclick=()=>post($('stop'),'cancel',{id:logId})
$('confirm').onclick=()=>post($('confirm'),'delete',{id:removeId})
document.addEventListener('click',e=>{
  const b=e.target.closest('button')
  if(!b)return
  const data=b.dataset
  if(data.sort)sortFleet(data.sort)
  if(data.inspect){
    inspectId=data.inspect;inspectResource=data.resource
    inspect()
    $('inspector').showModal()
  }
  if(data.cacheOp)manageCache(data)
  if(data.caches){
    $('inspector').close()
    location.hash='caches';render()
    $('cacheDevice').value=device(data.caches)?.cache?data.caches:'';caches()
  }
  if(data.compose||data.create){
    $('inspector').close()
    compose(data.create?'volume':'job')
    field.device.value=data.create||data.compose;hint()
  }
  if('volumes' in data){$('inspector').close();location.hash='volumes'}
  if('newVolume' in data)compose('volume')
  if('close' in data){requestId++;const d=b.closest('dialog');if(d===$('pairing'))clearPairing();d.close()}
  if(data.tab)filter(data.tab)
  if('pair' in data)openServiceAction()
  if(data.profile&&confirm('Run the pinned CI profile on this device?')){
    b.disabled=true
    api('profile',{profile:data.profile,device:data.device}).then(refresh).catch(e=>{alert(e.message);b.disabled=false})
  }
  if(data.archive)openArchive(data.archive,undefined,data.archive==='jobs'?'Job history':'Workflow history')
  if(data.metrics)openMeasurements('devices',data.metrics,hostName(data.metrics)+' · Resources')
  if(data.samples)openMeasurements('samples',data.samples,$('logTitle').textContent+' · Resources')
  if(data.flow)openWorkflow(data.flow)
  if(data.run)compose('job',data.run)
  if(data.log)openRecord('jobs',data.log)
  if(data.delete){
    const w=get(state.volumes,data.delete)
    removeId=w.id
    $('warning').textContent='Deleting “'+w.name+'” permanently removes its files and releases its disk reservation.'
    show('remove')
  }
})
$('pairing').onclose=clearPairing
$('copyToken').onclick=()=>{
  if(!pairReady||!$('pairToken').textContent)return
  const r=document.createRange(),sel=getSelection()
  r.selectNodeContents($('pairToken'));sel.removeAllRanges();sel.addRange(r)
  $('copyToken').textContent=document.execCommand('copy')?'Copied':'Selected'
}
async function poll(){
  await refresh()
  setTimeout(poll,document.hidden?12000:2500)
}
document.addEventListener('visibilitychange',()=>{if(!document.hidden)refresh()})
poll()
