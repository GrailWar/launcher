import {$,action,confirmAction,esc,fail,hide,icon,invoke,modal,profileView,show,type Profile,type Provider} from './ui'

type Pair={id:string,code:string,expires:number}
type Intent='login'|'link'|'unlink'
const labels={steam:'Steam',microsoft:'Microsoft'}
export const hasSteam=(p:Profile|null)=>!!p?.steam&&p.provider!=='microsoft'
export const otherProvider=(p:Profile):Provider=>p.provider==='microsoft'?'steam':'microsoft'

export async function accountPanel(p:Profile|null,locked:boolean,refresh:(current:Profile)=>boolean) {
  const disabled=locked?'disabled':''
  if(!p){
    show('Вход в GrailWar',`<p>Для игры в Garry’s Mod войдите через Steam. Браузер откроет страницу подтверждения.</p>
      <div class="sign-options">${action('login','Продолжить через Steam','steam','primary',disabled)}</div>`,'compact')
    const buttons=$('.sign-options')
    if(locked)return
    const providers=await invoke<Provider[]>('login_providers').catch(():Provider[]=>[])
    if(buttons.isConnected&&modal().open&&providers.includes('microsoft')){
      buttons.insertAdjacentHTML('beforeend',action('login-microsoft','Продолжить через Microsoft','user','lite')+
        '<small>Уже играете через Steam? Войдите через Steam и привяжите Microsoft в профиле. Первый вход через Microsoft создаст отдельный профиль.</small>')
    }
    return
  }
  const links=(current:Profile)=>{
    const other=otherProvider(current)
    const linked=current.providers?.includes(other)
    return current.links_enabled?`<div class="identity-link row between">
      <span>${icon(linked?'check':'user',18)} ${labels[other]} <small>${linked?'Привязан':'Не привязан'}</small></span>
      ${action(`${linked?'unlink':'link'}-${other}`,linked?'Отвязать':'Привязать',undefined,'lite',disabled)}</div>`:''
  }
  // A cancelled link may already have completed on the server. Keep local
  // logout available while checking the list on demand, even if offline.
  const checking=p.account_id&&!locked
  show('Профиль GrailWar',`<div id="account-details">${profileView(p)}</div>
    <div id="account-links" role="status">${checking?'<small>Проверяем способы входа…</small>':links(p)}</div>
    ${p.account_id?`<p class="account-id">ID GrailWar <span class="selectable">${esc(p.account_id)}</span></p>`:''}
    ${hasSteam(p)?'':'<p>Для Garry’s Mod выйдите из профиля и выберите вход через Steam.</p>'}
    <div class="row between">${action('page/home','Сайт GrailWar','external','link')}${action('logout','Выйти','exit','lite',disabled)}</div>`,'compact')
  if(!checking)return
  const panel=$('#account-links')
  const current=await invoke<Profile|null>('profile').catch(()=>null)
  if(!panel.isConnected||!modal().open)return
  if(!current||current.account_id!==p.account_id||current.provider!==p.provider||current.steam!==p.steam||current.scope!==p.scope||!refresh(current)){
    panel.textContent='Не удалось проверить способы входа. Откройте профиль ещё раз.'
    return
  }
  $('#account-details').innerHTML=profileView(current)
  panel.innerHTML=links(current)
}

export function confirmUnlink(p:Profile,provider:Provider){
  if(p.links_enabled&&otherProvider(p)===provider&&p.providers?.includes(provider)){
    confirmAction(`Отвязать ${labels[provider]}?`,`Завершатся все сеансы входа через ${labels[provider]}. Данные Garry’s Mod сохранятся за Steam. Для отвязки подтвердите оба аккаунта в браузере.`,'Продолжить',`confirm-unlink-${provider}`,'danger')
  }
}

let flow=0
let completing=false
export async function connect(onSuccess:(p:Profile)=>void,provider:Provider='steam',intent:Intent='login'){
  if(completing)return
  const n=++flow
  const title={login:'Вход через ',link:'Привязать ',unlink:'Отвязать '}[intent]+labels[provider]
  show(title,'<p>Запрашиваем подтверждение у grailwar.ru…</p>','compact')
  let content=$('.modal-inner',modal())
  const visible=()=>n===flow&&content.isConnected&&modal().open
  let pair:Pair|undefined
  const cancel=()=>{
    if(!pair)return
    void invoke('cancel_login',{id:pair.id}).catch(()=>{})
    pair=undefined
  }
  // Browsers queue the close event. A previous dialog can deliver its event
  // after the next one has opened on the same <dialog> element.
  const closed=()=>{if(!visible()){if(n===flow)flow++;cancel()}}
  modal().addEventListener('close',closed)
  try{
    pair=await invoke<Pair>('login',{provider,action:intent})
    if(!visible())return
    const {id,expires}=pair
    await invoke('open_login',{id})
    if(!visible())return
    const instruction=intent==='login'?`подтвердите вход через ${labels[provider]}`:'подтвердите оба аккаунта и выбранное действие'
    show(title,`<p>Сверьте код в браузере и ${instruction} на сайте GrailWar.</p>
      <div class="code">${esc(pair.code)}</div><p class="muted">Если код отличается, закройте страницу и отмените запрос.</p>
      <div class="row end">${action('back','Отменить',undefined,'lite')}</div>`,'compact')
    content=$('.modal-inner',modal())
    while(visible()&&Date.now()<expires*1000){
      await new Promise(resolve=>setTimeout(resolve,2400))
      if(!visible())return
      if(Date.now()>=expires*1000)break
      const ready=await invoke<boolean>('exchange',{id})
      if(!visible())return
      if(!ready)continue
      // The confirmed login stays in Rust until this final, local commit.
      modal().removeEventListener('close',closed)
      content.innerHTML='<p role="status">Сохраняем профиль…</p>'
      $<HTMLButtonElement>('[data-action="back"]',modal()).disabled=true
      const keepOpen=(e:Event)=>e.preventDefault()
      modal().addEventListener('cancel',keepOpen)
      completing=true
      let profile:Profile
      try{profile=await invoke<Profile>('finish_login',{id})}
      finally{modal().removeEventListener('cancel',keepOpen);completing=false}
      pair=undefined
      if(visible())hide()
      onSuccess(profile)
      return
    }
    if(visible())throw Error('Срок подтверждения истёк.')
  }catch(e){if(visible()){hide();fail(e)}}
  finally{
    modal().removeEventListener('close',closed)
    cancel()
  }
}
