import {$,action,confirmAction,esc,fail,hide,icon,invoke,modal,profileView,show,type Profile,type Provider} from './ui'

type Pair={id:string,code:string,expires:number}
type Intent='login'|'link'|'unlink'
const labels={steam:'Steam',microsoft:'Microsoft'}
export const hasSteam=(p:Profile|null)=>!!p?.steam&&p.provider!=='microsoft'
export const otherProvider=(p:Profile):Provider=>p.provider==='microsoft'?'steam':'microsoft'

export async function accountPanel(p:Profile|null,locked:boolean) {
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
  const other=otherProvider(p)
  const linked=p.providers?.includes(other)
  const manage=p.links_enabled?`<div class="identity-link row between">
    <span>${icon(linked?'check':'user',18)} ${labels[other]} <small>${linked?'Привязан':'Не привязан'}</small></span>
    ${action(`${linked?'unlink':'link'}-${other}`,linked?'Отвязать':'Привязать',undefined,'lite',disabled)}</div>`:''
  show('Профиль GrailWar',`${profileView(p)}${manage}
    ${p.account_id?`<p class="account-id">ID GrailWar <span class="selectable">${esc(p.account_id)}</span></p>`:''}
    ${hasSteam(p)?'':'<p>Для Garry’s Mod выйдите из профиля и выберите вход через Steam.</p>'}
    <div class="row between">${action('page/home','Сайт GrailWar','external','link')}${action('logout','Выйти','exit','lite',disabled)}</div>`,'compact')
}

export function confirmUnlink(p:Profile,provider:Provider){
  if(p.links_enabled&&otherProvider(p)===provider&&p.providers?.includes(provider)){
    confirmAction(`Отвязать ${labels[provider]}?`,`Завершатся все сеансы входа через ${labels[provider]}. Данные Garry’s Mod сохранятся за Steam. Для отвязки подтвердите оба аккаунта в браузере.`,'Продолжить',`confirm-unlink-${provider}`,'danger')
  }
}

let flow=0
export async function connect(onSuccess:(p:Profile)=>void,provider:Provider='steam',intent:Intent='login'){
  const n=++flow
  const title={login:'Вход через ',link:'Привязать ',unlink:'Отвязать '}[intent]+labels[provider]
  show(title,'<p>Запрашиваем подтверждение у grailwar.ru…</p>','compact')
  let pair:Pair|undefined
  const cancel=()=>{if(pair)void invoke('cancel_login',{id:pair.id}).catch(()=>{})}
  const closed=()=>{if(n===flow){flow++;cancel()}}
  modal().addEventListener('close',closed,{once:true})
  try{
    pair=await invoke<Pair>('login',{provider,action:intent})
    if(n!==flow){cancel();return}
    const instruction=intent==='login'?`подтвердите вход через ${labels[provider]}`:'подтвердите оба аккаунта и выбранное действие'
    show(title,`<p>Сверьте код в браузере и ${instruction} на сайте GrailWar.</p>
      <div class="code">${esc(pair.code)}</div><p class="muted">Если код отличается, закройте страницу и отмените запрос.</p>
      <div class="row end">${action('back','Отменить',undefined,'lite')}</div>`,'compact')
    while(n===flow&&Date.now()<pair.expires*1000){
      await new Promise(resolve=>setTimeout(resolve,2400))
      if(n!==flow)return
      const profile=await invoke<Profile|null>('exchange',{id:pair.id})
      if(profile){
        modal().removeEventListener('close',closed)
        if(n===flow)hide()
        onSuccess(profile)
        return
      }
    }
    if(n===flow)throw Error('Срок подтверждения истёк.')
  }catch(e){if(n===flow){hide();fail(e)}}
}
