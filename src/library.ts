import {$,esc,hide,html,ib,icon,modal,show} from './ui'
import {phases,type Overview} from './views'

// Only Garry's Mod has a launch adapter in the v1 client.
const projects=[
  {id:'grailwar',name:'GrailWar',subtitle:'Garry’s Mod'},
  {id:'enua',name:'Enua',subtitle:'Minecraft Java Edition'}
] as const
type ProjectId=typeof projects[number]['id']
const projectButton=(p:typeof projects[number],card=false)=>
  `<button class="${card?'project-card':'project-icon'} ${p.id}" data-action="project-${p.id}"
    aria-label="${p.name} · ${p.subtitle}" title="${p.name} · ${p.subtitle}">
    <span class="cover"></span>${card?`<span><b>${p.name}</b>${p.subtitle}</span>${icon('right')}`:''}</button>`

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
    <div class="project-list">${projects.map(p=>projectButton(p)).join('')}</div>
    <div class="flex-gap" data-tauri-drag-region></div>
    ${ib('downloads','Загрузки','download',21)}
    ${ib('settings','Настройки','settings',22)}`
  $('#project-title').innerHTML=wordmark
  $('#next-title').innerHTML=enuaWordmark
  selectProject('grailwar')
}

export function library(){
  show('Все проекты',`<div class="library-list">${projects.map(p=>projectButton(p,true)).join('')}</div>`,'library','GrailWar')
}

export const inPreview=()=>$('#launcher').dataset.project==='enua'
export function selectProject(id:ProjectId){
  $('#launcher').dataset.project=id
  $('#hero').hidden=inPreview()
  $('#preview').hidden=!inPreview()
  $('#rail').querySelectorAll<HTMLButtonElement>('.project-icon').forEach(button=>{
    button.setAttribute('aria-pressed',String(button.dataset.action==='project-'+id))
  })
  if(modal()?.open)hide()
}

export function downloads(data:Overview){
  if(!modal().open||modal().className!=='downloads'){
    show('Загрузки','<div id="download-details"></div>','downloads','GrailWar')
  }
  const p=data.progress
  const label=p?phases[p.phase]||'Подготовка':'Нет активных загрузок'
  html($('#download-details'),p
    ?`<p>${p.phase==='launcher'?'GrailWar Launcher':'GrailWar · Garry’s Mod'}</p>${$('#transfer').innerHTML}`
    :`<div class="empty-downloads">${icon('download',30)}<b>${esc(label)}</b></div>`)
}
