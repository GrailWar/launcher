import {$,esc,action,ib,icon,init,invoke,listen,toast,fail,html,titlebar,modal,connect,profileButton,profileView,show,hide,confirmAction,size,duration,type Profile} from '../../shared/ui'
import {scene} from './scene'
import {canJoin,selected,phases,serverRow,serverList,feed,preferences,setTab,readSettings,consentText,diagnostics,report,discord,type Overview,type Info,type Progress,type Settings} from './views'
import './launcher.css'

let data:Overview
let local:Info|undefined
let profile:Profile|null=null
let pending=false,scheduled='',initialized=false,authorizedIntent=''
let intentTarget:{server:string,event:number}|null=null
let switching=false
const playable=()=>{const s=selected(data);return profile&&!switching&&!data.problem&&!data.config?.maintenance&&s&&canJoin(s)?s:undefined}
const isPlaying=()=>typeof data.activity==='object'
const inSession=()=>isPlaying()||data.activity==='connecting'
const nav=`<nav class="navigation">${action('home','Главная',undefined,'current')}${action('news','Новости')}${action('patchnotes','Обновления')}<button data-action="page/wiki">Вики ${icon('external',15)}</button></nav>`
$('#header').innerHTML=titlebar(nav)
$('#scene').innerHTML=scene()

function transfer(p:Progress|null){
  const node=$('#transfer')
  node.hidden=!p
  if(!p)return
  const files=p.phase==='download'||p.phase==='launcher'
  const percent=p.total?Math.min(100,Math.floor(p.done/p.total*100)):0
  const details=files?[
    p.bytes_per_sec?size(p.bytes_per_sec)+'/с':'',
    p.total?'Осталось '+size(p.remaining):'',
    p.eta_secs?'≈ '+duration(p.eta_secs):''
  ].filter(Boolean).join(' · '):''
  html(node,`<div class="row between"><b>${esc(phases[p.phase]||'Подготовка')}</b><span>${esc(details)}</span><b>${p.total?percent+'%':''}</b></div>
    <div class="meter ${p.total?'':'unknown'}"><i style="width:${percent}%"></i></div>`)
}
function footer(){
  const {progress,version,busy}=data
  const ready=local?.installed
  const headline=local?.problem?'Проверьте установку':ready?`Выпуск №${ready[0]} · ${esc(ready[1])}`:local?.game?'Garry’s Mod найден':'Проверка системы'
  const detail=local?.problem?'Открыть диагностику':local?.game?`x86-64  ·  Сборка ${esc(local.game.build)}`:'Ищем Steam и игру'
  html($('#client'),`<span class="inspection">${icon(local?.problem?'warning':ready?'shield':'monitor',23)}</span><span><b>${headline}</b><small>${detail}</small></span>${icon('right',16)}`)
  $('#client').hidden=!!progress
  transfer(progress)
  const status=data.discord
  const label=discord[status]||'Нет данных'
  html($('#discord'),`<button data-action="discord" title="Discord · ${esc(label)}" aria-label="Discord · ${esc(label)}" class="discord-status ${status}">
      ${icon('discord',21)}<span>Discord</span><i></i></button><span class="version">v${esc(version)}</span>`)
  $('#launcher').classList.toggle('busy',busy)
}
function render(){
  const busy=data.busy
  const playing=isPlaying(),session=inSession()
  $('#launcher').classList.toggle('playing',playing)
  $('#launcher').classList.toggle('session',session)
  html($('#server'),serverRow(data))
  const ready=playable()
  const staged=busy&&!playing&&data.mapStage==='ready'
  const stop=busy&&!staged
  const play=stop?(playing?'Завершить':session?'Отменить вход':'Отменить'):!staged&&data.menu?'Войти':'Играть'
  html($('#actions'),`<button id="play" ${busy||ready?'':'disabled aria-describedby="play-state"'} data-action="${staged?'enter-map':stop?'cancel':'play'}" class="${stop?'secondary':''}">
    ${icon(stop?'stop':'play',stop?16:21)}${play}</button>
    ${ib('diagnostics','Диагностика и восстановление','wrench',22,'service')}`)
  const hint=$('#play-state')
  hint.hidden=busy?!session:!!ready&&!data.menu&&!ready.generation
  if(!hint.hidden){
    const s=selected(data)
    html(hint,staged?'Карта загружена'+action('cancel','Отменить',undefined,'link')
      :session?(playing?esc(data.label):data.mapStage==='loading'?'Загружаем карту в GMod':data.mapStage==='entering'?'Подтверждаем вход':esc(data.label))+(data.connect&&!playing&&data.mapStage!=='entering'?action('join-help','Нет подключения?',undefined,'link'):'')
      :!initialized||switching?'Проверяем доступ…'
      :!profile?action('login','Войти через Steam','steam','link')
      :data.problem||!s?action('reload','Проверить доступ','refresh','link')
      :data.config?.maintenance||s.state==='MAINTENANCE'?'На сервере технические работы'
      :s.state==='OFFLINE'?'Сервер не в сети'
      :ready?action('load-map','Загрузить карту','play','link')+(data.menu?'<span>Из меню GMod</span>':action('prelaunch','Только меню',undefined,'link'))
      :`<span>Нет подтверждённой игры</span>${action('page/games','Расписание','external','link')}`)
  }
  footer()
}
async function overview(){
  data=await invoke<Overview>('overview')
  render()
  if(modal().open){
    const type=modal().className
    if(type==='servers')serverList(data)
    if(type==='news'||type==='patchnotes')feed(data,type)
  }
  if(initialized&&data.config&&!data.problem&&!switching&&!data.busy&&!pending&&data.settings.auto_update&&!modal().open){
    const s=selected(data)
    const key=data.settings.consent&&profile&&s
      ?[profile.steam,s.channel,s.generation||0,data.settings.prelaunch&&canJoin(s)?'menu':'files'].join('/')
      :data.config.updater&&local?.updater?'launcher':''
    if(key&&scheduled!==key){
      scheduled=key
      await run('auto')
    }
  }
}
async function inspect(extended=false){
  const d=await invoke<Info>('diagnostics',{extended})
  local=d
  if(data)footer()
  return d
}
function account(){
  if(!profile){
    show('Вход через Steam',`<p>Войдите на сайте GrailWar через браузер. Для подключения к серверу потребуется лицензионная версия Garry’s Mod.</p>
    <div class="row end">${action('login','Продолжить через Steam','steam','primary')}</div>`,'compact')
  }else{
    show('Профиль',`${profileView(profile)}<div class="row between">${action('page/home','Сайт GrailWar','external','link')}${action('logout','Выйти','exit','lite',data.busy?'disabled':'')}</div>`,'compact')
  }
}
async function save(settings:Settings){
  await invoke('save',{settings});await overview()
}
async function signedIn(p:Profile){
  switching=true
  profile=p;profileButton(p);render()
  try{await invoke('refresh');toast('Вход выполнен.')}
  finally{switching=false;await overview()}
}
async function run(operation:string,accepted=false){
  if(data.busy||pending){throw new Error('Дождитесь окончания операции.')}
  const joining=operation==='play'||operation==='load_map'
  if(joining){
    const s=playable()
    if(!s||!s.play)throw new Error('Проверьте запись на игру и назначенный сервер.')
    if(!accepted&&operation==='play')intentTarget={server:s.id,event:s.play.event}
    if(intentTarget?.server!==s.id||intentTarget.event!==s.play.event)throw new Error('Назначение изменилось. Нажмите «Играть» ещё раз.')
  }
  if(joining||['prelaunch','repair','install'].includes(operation)){
    if(!profile){
      authorizedIntent=operation
      await connect(p=>{void signedIn(p).then(()=>run(operation)).catch(fail)})
      return
    }
    if(!data.settings.consent){
      authorizedIntent=operation
      show('Допуск к игре',`${consentText()}<div class="row end">${action('back','Отмена',undefined,'lite')}${action('accept','Разрешить и продолжить',undefined,'primary')}</div>`,'compact')
      return
    }
  }
  pending=true
  if(operation!=='auto')hide()
  try{
    const msg=await invoke<string>('perform',{operation,target:joining?intentTarget:null})
    if(msg)toast(msg)
    const s=selected(data)
    if(profile&&s&&(joining||['prelaunch','repair','install'].includes(operation)))scheduled=[profile.steam,s.channel,s.generation||0,data.settings.prelaunch&&canJoin(s)?'menu':'files'].join('/')
  }catch(e){
    if(operation!=='auto'||profile)fail(e)
  }finally{
    pending=false
    await inspect()
    await overview()
  }
}
const maintenance:Record<string,string[]> = {
  clean:['Очистить кеш','Будут удалены устаревшие загрузки и недокачанные файлы вне текущего и предыдущего выпусков.','Очистить'],
  restore:['Восстановить графику','Отключить изменения DXVK и CEF и вернуть библиотеки из управляемой резервной копии. Закройте игру перед восстановлением.','Восстановить'],
  steam:['Проверка игры в Steam','Лаунчер отключит управляемые DXVK и CEF, вернёт оригинальные библиотеки и вызовет проверку файлов Garry’s Mod в Steam.','Открыть Steam'],
  repair:['Восстановление клиента','Все пакеты и установленные ресурсы будут прочитаны и проверены. Отсутствующие и повреждённые файлы загрузятся заново.','Начать'],
  upgrade:['Обновить лаунчер','Проверить наличие подписанного обновления. Если новая версия доступна, установщик перезапустит приложение.','Проверить']
}
async function handle(id:string,node:HTMLElement){
  if(!data&&id!=='home')return
  if(maintenance[id]){
    const [title,copy,button]=maintenance[id]
    confirmAction(title,copy,button,'run/'+id)
    return
  }
  if(id.startsWith('run/')){await run(id.slice(4));return}
  switch(id){
    case 'home':hide();await invoke('refresh');return
    case 'login':await connect(p=>{void signedIn(p).catch(fail)});break
    case 'logout':
      hide()
      try{await invoke('logout')}finally{
        profile=null;profileButton(null);scheduled='';intentTarget=null;render()
        await invoke('refresh').catch(fail);await overview()
      }
      break
    case 'account':account();break
    case 'play':await run('play');break
    case 'load-map':{
      const s=playable()
      if(!s?.play)return
      intentTarget={server:s.id,event:s.play.event}
      confirmAction('Загрузить карту заранее','GMod подключится к выбранному серверу и загрузит карту из GWP. Вы займёте место. После загрузки нажмите «Играть» в игре или лаунчере в течение двух минут. Для этого запуска Workshop отключён.','Загрузить карту','run/load_map')
      break
    }
    case 'enter-map':await invoke('enter_map');await overview();break
    case 'prelaunch':
      confirmAction('Быстрый вход','Steam откроет GMod без загрузки подписок Workshop. Дождитесь главного меню и вернитесь в лаунчер. Подключение начнётся только по кнопке «Войти».','Запустить','run/prelaunch')
      break
    case 'join-help':
      if(data.connect&&data.activity==='connecting')show('Вход из меню',`<p>Подтвердите подключение в Steam. Если игра осталась в меню, выполните в консоли GMod</p><pre>connect ${esc(data.connect)}</pre><p>Если допуск истёк, отмените вход и повторите попытку через лаунчер.</p>${action('back','Закрыть',undefined,'lite')}`,'compact')
      break
    case 'accept':await save({...data.settings,consent:true});hide();await run(authorizedIntent,true);break
    case 'cancel':
      if(inSession())confirmAction('Завершить сессию','Допуск на сервер будет отозван. Garry’s Mod останется открыт.','Завершить','end','danger')
      else await invoke('cancel')
      break
    case 'end':hide();await invoke('cancel');break
    case 'servers':serverList(data);break
    case 'select':await save({...data.settings,server:node.dataset.server!});hide();break
    case 'news':case 'patchnotes':feed(data,id);break
    case 'reload':
      node.setAttribute('disabled','')
      try{await invoke('refresh')}finally{node.removeAttribute('disabled');await overview()}
      break
    case 'discord':preferences(data,'discord');break
    case 'settings':preferences(data);break
    case 'tab':setTab(node.dataset.tab!);break
    case 'save':{
      const s=readSettings(data.settings)
      if(!s)return
      try{await save(s);hide();toast('Настройки сохранены.')}catch(e){$('#form-error').textContent=String(e)}
      break
    }
    case 'reset-steam':case 'choose':
      await invoke('choose_steam',{reset:id==='reset-steam'});await inspect();toast('Путь к игре проверен.');break
    case 'diagnostics':{
      show('Диагностика','<p>Проверяем Steam, пакеты и видеодрайвер…</p>','pending')
      const d=await inspect(true)
      if(modal().open&&modal().className==='pending')diagnostics(data,d)
      break
    }
    case 'report':report();break
    case 'send':
      await invoke('report',{code:$<HTMLSelectElement>('#issue').value})
      hide();toast('Код ошибки передан на сайт.');break
  }
}
init(handle,()=>{if(data?.busy)toast('Лаунчер свёрнут до завершения операции.');return true})
const pause=()=>document.body.classList.toggle('sleep',document.hidden||!document.hasFocus())
document.addEventListener('visibilitychange',pause);window.addEventListener('blur',pause);window.addEventListener('focus',pause)
async function start(){
  await listen<string>('release-notes',({payload})=>toast(payload))
  await listen('change',()=>void overview().catch(fail))
  await listen<Progress>('progress',({payload})=>{if(data){data.progress=payload;footer()}})
  const user=invoke<Profile|null>('profile').then(p=>{profile=p;profileButton(profile)}).catch(e=>{profileButton(null);fail(e)})
  const machine=inspect()
  await overview()
  await Promise.all([user,machine])
  initialized=true
  await overview()
}
void start().catch(fail)
