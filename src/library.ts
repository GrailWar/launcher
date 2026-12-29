import {$,esc,hide,html,ib,icon,invoke,modal,show} from './ui'
import {current,unavailable,type Project} from './project'
import type {Overview} from './views'

let projects:Project[]=[]
let selection=''
let artwork=''
let catalogKey=''
const illustration=(p?:Project)=>p?.cover==='enua'?'enua':p?.cover==='grailwar'?'grailwar':'standard'
function projectButton(p:Project,card=false){
  const label=esc(`${p.name} · ${p.game_name}`)
  const initial=illustration(p)==='standard'?esc(Array.from(p.name)[0]?.toUpperCase()):''
  return `<button type="button" class="${card?'project-card':'project-icon'} ${illustration(p)}" data-action="project-${esc(p.project_id)}"
    aria-label="${label}" title="${label}">
    <span aria-hidden="true" class="cover" data-art="${esc(p.cover_hash||'')}">${initial}</span>${card?`<span><b>${esc(p.name)}</b>${esc(p.game_name)}</span>${icon('right')}`:''}</button>`
}

// Custom lettering. The elongated central stroke carries the four-pointed star of the emblem.
const wordmark=`<svg viewBox="0 0 513 108" aria-hidden="true" fill="currentColor" fill-rule="evenodd">
  <g transform="translate(18 19) skewX(-11)">
    <path d="M66 0H17L0 17V70H49L66 53V29H31L42 42H50V50L44 56H16V21L23 14H53Z"/>
    <path d="M74 0H125L137 12V34L121 46L136 65L134 70H119L91 34H115L121 29V17L118 14H90V70H74Z"/>
    <path d="M136 70L170 0H187L215 70H197L178 20L165 51H181L186 64H159L156 70Z"/>
    <path d="M250 0H266V56H293L298 70H250Z"/>
    <path d="M276 0H294L310 44L329 0H343L354 44L374 0H392L359 70H344L333 29L315 70H300Z"/>
    <path d="M364 70L398 0H415L443 70H425L406 20L393 51H409L414 64H387L384 70Z"/>
    <path d="M437 0H484L497 12V34L481 46L501 70H480L455 34H475L481 29V17L478 14H453V70H449L437 40Z"/>
    <path fill="var(--ice)" d="M231 -18L237 7L253 12L237 18V58L231 87L225 58V18L209 12L225 7Z"/>
  </g></svg><span>Война за Грааль</span>`

const enuaWordmark=`<svg viewBox="0 0 386 108" aria-hidden="true" fill="currentColor" fill-rule="evenodd">
  <path d="M1 9H73L75 30L63 15H24V49H53L62 40V64L53 55H24V93H63L79 76L74 99H1L11 92V16Z"/>
  <path d="M92 9H114L175 78V16L164 9H192L182 16V103L111 22V92L122 99H93L104 92V21Z"/>
  <path d="M204 9H239L228 16V68Q228 94 253 94Q280 94 280 66V16L269 9H298L287 16V67Q287 102 251 102Q215 102 215 68V16Z"/>
  <path d="M287 99L298 91L337 3L375 92L386 99H349L359 92L333 29L306 92L317 99Z"/>
  <path fill="var(--ice)" d="M333 53L337 65L351 69L337 73L333 87L329 73L315 69L329 65Z"/>
</svg>`

export function mountLibrary(){
  $('#rail').innerHTML=`<div class="brand" data-tauri-drag-region><img alt="GrailWar" src="/logo.png"></div>
    ${ib('library','Все проекты','library',21)}
    <div class="project-list" role="group" aria-label="Проекты"></div>
    <div class="flex-gap" data-tauri-drag-region></div>
    ${ib('downloads','Загрузки','download',21)}`
  $('#account').insertAdjacentHTML('beforebegin',ib('settings','Настройки','settings',21,'header-settings'))
}

export function library(){
  show('Все проекты',projects.length?`<div class="library-list">${projects.map(p=>projectButton(p,true)).join('')}</div>`
    :'<p>Нет доступных проектов. Проверьте подключение и доступ к библиотеке.</p><button class="lite" data-action="reload">Обновить</button>','library','GrailWar')
  applyArtwork()
}

// The webview never accepts a remote URL. Rust checks the public GitHub
// origin, size, WebP dimensions and content hash before returning an image.
const covers=new Map<string,string>()
function applyArtwork(){
  const paint=(node:HTMLElement,hash:string)=>{
    const url=covers.get(hash)
    node.style.backgroundImage=url?`url("${url}")`:''
    if(url&&node.classList.contains('cover'))node.textContent=''
  }
  paint($('#scene'),artwork)
  document.querySelectorAll<HTMLElement>('[data-art]').forEach(n=>paint(n,n.dataset.art||''))
}
function image(p?:Project){
  const hash=p?.cover_hash||''
  if(artwork===hash)return
  artwork=hash
  applyArtwork()
  if(!p||!hash||covers.has(hash))return
  void invoke<string>('project_cover',{projectId:p.project_id,hash}).then(value=>{
    if(!value.startsWith('data:image/webp;base64,')||!projects.some(item=>item.cover_hash===hash))return
    if(covers.size>=6)covers.delete(covers.keys().next().value!)
    covers.set(hash,value)
    applyArtwork()
  }).catch(()=>{/* Built-in artwork remains available offline. */})
}
export const inPreview=()=>!$('#preview').hidden
export function updateLibrary(data:Overview){
  const p=current(data),id=data.project_id
  const key=JSON.stringify(data.projects)
  const changed=key!==catalogKey
  if(changed){
    projects=data.projects
    catalogKey=key
    for(const hash of covers.keys())if(!projects.some(item=>item.cover_hash===hash))covers.delete(hash)
    html($('.project-list'),projects.map(p=>projectButton(p)).join(''))
    if(modal().open&&modal().className==='library')library()
    applyArtwork()
  }
  if(!changed&&selection===id)return
  if(selection!==id&&modal().open)hide()
  selection=id
  const preview=unavailable(p)
  const shell=$('#launcher')
  shell.dataset.project=id
  shell.dataset.cover=illustration(p)
  $('#hero').hidden=!!preview
  $('#preview').hidden=!preview
  const section=preview?'#preview':'#hero'
  const title=$(preview?'#next-title':'#project-title')
  const original=id==='grailwar'&&p?.name==='GrailWar'
  const enua=id==='enua'&&p?.name==='Enua'
  const name=p?.name||'Библиотека'
  title.setAttribute('aria-label',original?'GrailWar — Война за Грааль':name)
  title.setAttribute('title',name)
  title.classList.toggle('text-title',!original&&!enua)
  html(title,original?wordmark:enua?enuaWordmark:esc(name))
  html($(section+' .game-label'),p?`${esc(p.game_name)} <i></i> Roleplay`:'GrailWar')
  if(preview){
    $('#preview .soon').textContent=preview.label
    $('#preview p').textContent=preview.description
    const button=$('#preview .launch')
    button.textContent=preview.button
    button.dataset.action=preview.action
  }
  const home=$('#return-game')
  const main=projects.find(c=>c.project_id==='grailwar')||projects.find(c=>!unavailable(c))
  const other=main&&main.project_id!==id?main:undefined
  home.dataset.action=other?'project-'+other.project_id:'library'
  home.textContent=other?'Вернуться в '+other.name:'Все проекты'
  $('#rail').querySelectorAll<HTMLButtonElement>('.project-icon').forEach(button=>{
    button.setAttribute('aria-pressed',String(button.dataset.action==='project-'+id))
  })
  image(p)
}
