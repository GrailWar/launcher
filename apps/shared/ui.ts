import {invoke} from '@tauri-apps/api/core'
import {getCurrentWindow} from '@tauri-apps/api/window'
import {icon} from './icons'
import './common.css'
export {invoke,icon}
export {listen} from '@tauri-apps/api/event'
export type Profile={steam:string,name:string,staff:boolean,scope:string}
type Pair={id:string,code:string,expires:number}
export const $=<T extends HTMLElement=HTMLElement>(selector:string,root:ParentNode=document)=>root.querySelector<T>(selector)!
export const esc=(text:unknown)=>String(text??'').replace(/[<>"'&]/g,c=>({'<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;','&':'&amp;'}[c]!))
export function html(node:HTMLElement,text:string){if(node.innerHTML!==text) node.innerHTML=text}
export function size(bytes:number) {
  let i=0
  while(bytes>=1024&&i<4){i++;bytes/=1024}
  return bytes.toLocaleString('ru-RU',{maximumFractionDigits:bytes<10?2:1})+' '+['Б','КиБ','МиБ','ГиБ','ТиБ'][i]
}
export const integer=(n:number)=>n.toLocaleString('ru-RU')
export function duration(seconds:number) {
  const h=Math.floor(seconds/3600),m=Math.floor(seconds%3600/60)
  return [h&&h+' ч',m&&m+' мин',!h&&Math.ceil(seconds%60)+' с'].filter(Boolean).join(' ')
}
export const date=(n:number)=>new Date(n*1000).toLocaleString('ru-RU',{dateStyle:'medium',timeStyle:'short'})
export function action(id:string,label:string,shape?:string,cls='',attrs=''){
  return `<button type="button" class="${cls}" data-action="${esc(id)}" ${attrs}>${shape?icon(shape,18):''}${esc(label)}</button>`
}
export function ib(id:string,label:string,shape:string,sz=20,cls=''){
  return `<button type="button" class="ib ${cls}" title="${esc(label)}" aria-label="${esc(label)}" data-action="${esc(id)}">${icon(shape,sz)}</button>`
}
export function titlebar(nav:string,publisher=false){
  return `<div class="topbar" data-tauri-drag-region>
    <div class="identity" data-tauri-drag-region><img src="/logo.png" width="48" height="48" alt=""><b>GrailWar${publisher?'<em>Publisher</em>':''}</b></div>
    ${nav}<div class="flex-gap" data-tauri-drag-region></div>
    <button id="account" class="profile" data-action="account">${icon('user')}Профиль</button>
    ${publisher?'':ib('settings','Настройки','settings',22)}
    <div class="winbuttons">${ib('minimize','Свернуть','min',18)}${ib('maximize','Развернуть или восстановить','max',16)}${ib('close','Закрыть','close',19,'shut')}</div></div>`
}
let timer=0
export function toast(message:unknown,bad=false){
  if(!message)return
  const node=$('#toast')
  if(modal().open){
    let msg=$<HTMLElement>('#dialog-status')
    if(!msg){msg=document.createElement('div');msg.id='dialog-status';msg.setAttribute('role','status');modal().append(msg)}
    msg.className=bad?'problem':'good';msg.textContent=String(message);return
  }
  node.className=bad?'bad':''
  node.innerHTML=icon(bad?'warning':'check')+`<span>${esc(message)}</span>`+ib('dismiss','Скрыть','close',16)
  node.hidden=false
  window.clearTimeout(timer)
  timer=window.setTimeout(()=>node.hidden=true,bad?10000:4500)
}
export const fail=(e:unknown)=>toast(e instanceof Error?e.message:String(e),true)
export const modal=()=>$<HTMLDialogElement>('#modal')
export function show(title:string,content:string,cls='',subtitle=''){
  const d=modal()
  d.className=cls
  d.innerHTML=`<div class="modal-head"><div>${subtitle?`<div class="eyebrow">${esc(subtitle)}</div>`:''}<h2 id="modal-title">${esc(title)}</h2></div>${ib('back','Закрыть окно','close',24)}</div><div class="modal-inner">${content}</div>`
  if(!d.open)d.showModal()
  $('.modal-inner').scrollTop=0
}
export function hide(){if(modal().open)modal().close()}
export function confirmAction(title:string,copy:string,button:string,actionId:string,cls=''){
  show(title,`<p>${esc(copy)}</p><div class="row end">${action('back','Отмена',undefined,'lite')}${action(actionId,button,undefined,cls||'primary')}</div>`,'compact')
}
export const profileView=(p:Profile)=>`<div class="profile-line">${icon('steam',34)}<div><b>${esc(p.name||p.steam)}</b><span>Steam ID · ${esc(p.steam)}</span></div></div>`
export function profileButton(p:Profile|null){
  html($('#account'),p?`<span class="avatar">${esc((p.name||'GW').slice(0,1).toUpperCase())}</span><b>${esc(p.name||p.steam)}</b>`:icon('steam',22)+'Войти через Steam')
}
export const openPage=(kind:string,slug?:string)=>invoke<void>('page',{kind,slug:slug||null})
let flow=0
export async function connect(onSuccess:(p:Profile)=>void,publisher=false){
  const n=++flow
  show('Вход через Steam',`<p>Запрашиваем подтверждение у grailwar.ru…</p>`,'compact')
  modal().onclose=()=>{flow++;modal().onclose=null}
  try {
    const pair=await invoke<Pair>('login')
    if(n!==flow)return
    show('Подтвердите вход',`<p>Сверьте код в браузере и подтвердите вход через Steam на сайте GrailWar.${publisher?' Для публикации нужен аккаунт администратора GrailWar.':''}</p>
      <div class="code">${esc(pair.code)}</div><p class="muted">Если код отличается, закройте страницу и отмените вход.</p>
      <div class="row end">${action('back','Отменить',undefined,'lite')}</div>`,'compact')
    while(n===flow && Date.now()<pair.expires*1000){
      await new Promise(resolve=>setTimeout(resolve,2400))
      if(n!==flow)return
      const p=await invoke<Profile|null>('exchange',{id:pair.id})
      if(p){hide();onSuccess(p);return}
    }
    if(n===flow)throw new Error('Время подтверждения истекло. Начните вход заново.')
  }catch(e){if(n===flow){hide();fail(e)}}
}
export function init(handler:(action:string,node:HTMLElement)=>Promise<void>|void,closeTitle?:()=>boolean){
  document.body.insertAdjacentHTML('beforeend',`<dialog id="modal" aria-labelledby="modal-title"></dialog><div id="toast" role="status" hidden></div>`)
  modal().addEventListener('click',e=>{
    if(e.target!==modal())return
    const r=modal().getBoundingClientRect()
    if(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom)hide()
  })
  document.addEventListener('click',async e=>{
    const node=(e.target as HTMLElement).closest<HTMLElement>('[data-action]')
    if(!node||node.matches(':disabled'))return
    const id=node.dataset.action||''
    try{
      switch(id){
        case 'close':if(!closeTitle||closeTitle())await getCurrentWindow().close();return
        case 'maximize':await getCurrentWindow().toggleMaximize();return
        case 'minimize':await getCurrentWindow().minimize();return
        case 'back':hide();return
        case 'dismiss':$('#toast').hidden=true;return
      }
      if(id.startsWith('page/')){await openPage(id.slice(5),node.dataset.slug);return}
      await handler(id,node)
    }catch(error){fail(error)}
  })
  document.addEventListener('keydown',e=>{if(e.key==='F5'||e.ctrlKey&&e.key==='r')e.preventDefault()})
  window.addEventListener('unhandledrejection',e=>fail(e.reason))
}