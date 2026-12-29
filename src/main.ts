import {$,esc,action,ib,icon,init,invoke,listen,toast,fail,playerMessage,html,titlebar,modal,profileButton,show,hide,confirmAction,type Profile} from './ui'
import {accountPanel,confirmUnlink,connect,hasSteam,otherProvider} from './accounts'
import {inPreview,library,mountLibrary,updateLibrary} from './library'
import {current,fallback,hasSession,installation,reasonText,supports} from './project'
import {downloads,receive,transfer} from './downloads'
import {canJoin,selected,serverRow,serverList,feed,preferences,setTab,changedModules,readSettings,consentText,diagnostics,report,discord,moduleList,type ModuleInfo,type Health,type Overview,type Info,type Progress,type Settings} from './views'
import './launcher.css'

let data:Overview
let local:Health|undefined
let profile:Profile|null=null
let pending=false,initialized=false,authorizedIntent='',intentProject=''
let intentTarget:{server:string,event:number,project:string}|null=null
const scheduled=new Map<string,string>()
function releaseKey(settings=data.settings){
  const s=selected(data)
  return profile&&hasSteam(profile)&&s?.release
    ?[profile.steam,s.release,settings.prelaunch&&canJoin(s)?'menu':'files'].join('/'):''
}
function reserveRelease(settings=data.settings){
  const key=releaseKey(settings)
  if(key)scheduled.set(data.project_id,key)
}
let snapshot=0,probe=0,navigating=false
let ending:{projectId:string,operationId:string}|null=null
let switching=false
const recovering=()=>data.recovery==='restoring'||data.recovery==='failed'
const locked=()=>data.blocked||switching||recovering()||navigating
const playable=()=>{const s=selected(data);return !inPreview()&&hasSession(data)&&hasSteam(profile)&&local?.game&&!locked()&&!data.problem&&!data.config?.maintenance&&s?.release&&canJoin(s)?s:undefined}
const isPlaying=()=>typeof data.activity==='object'
const inSession=()=>isPlaying()||data.activity==='connecting'
const nav=`<nav class="navigation" aria-label="GrailWar">${action('home','Главная',undefined,'current')}${action('news','Новости')}${action('patchnotes','Обновления')}<button data-action="page/wiki">Вики ${icon('external',14)}</button></nav>`
$('#header').innerHTML=titlebar(nav)
mountLibrary()

function footer(){
  const {progress,version,busy}=data
  const installed=local?.installed
  const issue=local?.problem||data.recovery==='failed'
  const headline=issue?"Проверьте установку":recovering()?"Возвращаем файлы":installed?"Файлы установлены":local?.game?"Игра найдена":"Проверка системы"
  const detail=issue?"Восстановление":local?.game?"Garry’s Mod":"Ищем игру в Steam"
  html($('#client'),`<span class="inspection">${icon(issue?'warning':installed?'shield':'monitor',23)}</span><span><b>${headline}</b><small>${detail}</small></span>${icon('right',16)}`)
  $('#client').hidden=!!progress||inPreview()
  $('#return-game').hidden=!!progress||!inPreview()
  transfer(data)
  const status=data.discord
  const label=discord[status]||'Нет данных'
  html($('#discord'),`<button data-action="discord" title="Discord · ${esc(label)}" aria-label="Discord · ${esc(label)}" class="discord-status ${status}">
      ${icon('discord',21)}<span>Discord</span><i></i></button><span class="version">v${esc(version)}</span>`)
  $('#launcher').classList.toggle('busy',busy)
}
function render(){
  updateLibrary(data)
  const busy=data.busy
  const playing=isPlaying(),session=inSession()
  $('#launcher').classList.toggle('playing',playing)
  $('#launcher').classList.toggle('session',session)
  html($('#server'),serverRow(data,hasSteam(profile)))
  const ready=playable()
  const staged=busy&&!playing&&data.mapStage==='ready'
  const stop=busy&&!staged
  const install=hasSteam(profile)&&!busy&&!locked()&&!inPreview()?installation(data,local,selected(data)):undefined
  const primary=staged?'enter-map':stop?'cancel':install?.action||'play'
  const play=stop?(playing?'Завершить':session?'Отменить вход':data.operation?.can_cancel===false?'Завершаем…':'Отменить'):!staged&&data.menu?'Войти':install?.label||'Играть'
  const enabled=busy?(staged||data.operation?.can_cancel!==false):!pending&&(install||ready)
  const guest=initialized&&!busy&&!profile&&!switching&&!recovering()
  html($('#actions'),`${guest?action('login','Войти через Steam','steam','launch sign-in'):''}
    <button id="play" ${guest?'hidden':''} ${enabled?'':'disabled aria-describedby="play-state"'} data-action="${primary}" class="launch ${stop?'secondary':''}${install?' setup':''}">
    ${icon(stop?'stop':install?'download':'play',stop?16:21)}${play}</button>
    ${ib('diagnostics','Проверка и восстановление','wrench',22,'service')}`)
  const hint=$('#play-state')
  hint.hidden=busy&&!session
  if(!hint.hidden){
    const s=selected(data)
    html(hint,staged?'Карта загружена'+action('cancel','Отменить',undefined,'link')
      :session?(playing?esc(data.label):data.mapStage==='loading'?'Загружаем карту в GMod':data.mapStage==='entering'?'Подтверждаем вход':esc(data.label))+(data.connect&&!playing&&data.mapStage!=='entering'?action('join-help','Нет подключения?',undefined,'link'):'')
      :data.recovery==='failed'?'Не удалось вернуть файлы Steam. '+action('restore','Повторить',undefined,'link')
      :data.recovery==='restoring'?'Восстанавливаем файлы Steam…'
      :data.blocked?'Другой проект использует игру. '+action('downloads','Подробнее',undefined,'link')
      :!initialized||switching?'Проверяем доступ…'
      :!profile?action('page/games','Расписание игр','calendar','link')
      :!hasSteam(profile)?action('account','Для игры войдите через Steam','steam','link')
      :data.problem?`Нет связи с сайтом. ${action('reload','Повторить','refresh','link')}`
      :local?.code==='install'?esc(reasonText('install'))
      :local&&!local.game?'Проверьте Garry’s Mod в Steam. '+action('settings','Настройки',undefined,'link')
      :!s?action('reload','Проверить доступ','refresh','link')
      :data.config?.maintenance||s.state==='MAINTENANCE'?'На сервере технические работы'
      :data.outcome?.code==='update'?action('upgrade','Проверить обновления лаунчера','refresh','link')
      :data.outcome?.code==='storage'?`${esc(reasonText('storage'))} ${action('clean','Очистить кеш',undefined,'link')}`
      :data.outcome?.code==='access'?`${esc(reasonText('access'))} ${action('account','Профиль',undefined,'link')}`
      :data.outcome?.code==='selection'||data.outcome?.code==='network'?`${esc(reasonText(data.outcome.code))} ${action('reload','Проверить','refresh','link')}`
      :install?esc(reasonText(data.outcome?.code)||(local?.resumable?'Сохранённые файлы будут проверены.':'После установки можно будет подключиться к игре.'))
      :s.state==='OFFLINE'?'Сервер не в сети'
      :canJoin(s)&&!s.release?'Игровые ресурсы пока недоступны. '+action('reload','Проверить','refresh','link')
      :!hasSession(data)?'Вход на сервер пока недоступен.'
      :ready?supports(data,'preload')?action('load-map','Загрузить карту','play','link')+(data.menu?'<span>Из меню GMod</span>':action('prelaunch','Только меню',undefined,'link')):'Игра доступна для входа'
      :`<span>Нет подтверждённой игры</span>${action('page/games','Расписание','external','link')}`)
  }
  footer()
}
async function overview(){
  const n=++snapshot
  const next=await invoke<Overview>('overview')
  if(n!==snapshot)return
  next.projects??=fallback
  next.project_id??='grailwar'
  const changed=next.project_id!==data?.project_id
  const wasPreview=inPreview()
  if(data&&modal().open){
    const before=current(data),after=current(next)
    const updated=changed||before?.revision!==after?.revision||before?.state!==after?.state
    const settings=modal().className==='settings'
    const bound=settings||['diagnostics','pending','servers'].includes(modal().className)||
      modal().querySelector('[data-action^="run/"],[data-action="accept"],[data-action="send"]')
    const staleModules=settings&&$('#module-list').dataset.loaded&&(
      selected(data)?.id!==selected(next)?.id||selected(data)?.release!==selected(next)?.release||next.problem)
    if((updated&&bound)||staleModules){
      hide()
      modal().replaceChildren()
      toast(settings?'Проект или состав модулей изменился. Откройте настройки ещё раз.':'Проект изменился. Повторите действие.')
    }
  }
  if(changed){
    local=undefined
    intentTarget=null
    intentProject=''
    authorizedIntent=''
  }
  // A slow IPC reply can race a progress event emitted by the same job.
  const active=data?.operation
  if(active&&active.operation_id===next.operation?.operation_id&&active.sequence>next.operation.sequence){
    next.operation={...next.operation,sequence:active.sequence,progress:active.progress}
    next.progress=active.project_id===next.project_id?active.progress:null
  }
  data=next
  render()
  if((changed||wasPreview)&&!inPreview())await inspect()
  if(n!==snapshot)return
  if(modal().open){
    const type=modal().className
    if(type==='servers'&&!modal().querySelector('[aria-busy="true"]'))serverList(data)
    if(type==='news'||type==='patchnotes')feed(data,type)
  }
  if(initialized&&!inPreview()&&data.config&&!data.problem&&!locked()&&!data.busy&&!pending&&data.settings.auto_update&&!modal().open){
    const key=data.settings.consent&&profile&&local?.game&&!local.resumable
      ?releaseKey()
      :data.config.updater&&local?.updater&&!local.resumable&&!profile?'launcher':''
    if(key&&scheduled.get(data.project_id)!==key){
      scheduled.set(data.project_id,key)
      await run('auto')
    }
  }
}
async function inspect(showError=()=>true){
  const n=++probe
  if(!data||inPreview())return
  const projectId=data.project_id
  let result:Health
  try{result=await invoke<Health>('diagnostics',{extended:false,projectId})}
  catch(e){if(n===probe&&projectId===data.project_id&&!inPreview()&&showError())fail(e);return}
  if(n!==probe||projectId!==data.project_id||inPreview())return
  local=result
  render()
  return result
}
const accountLocked=()=>!!(!initialized||data.busy||data.operation||data.menu||data.blocked||switching||pending)
function openAccount(){
  const owner=profile
  return accountPanel(owner,accountLocked(),current=>{
    if(owner!==profile||accountLocked())return false
    profile=current
    profileButton(current)
    return true
  })
}
async function save(settings:Settings,moduleRevision?:string){
  const projectId=data.project_id
  await invoke('save',{settings,projectId,moduleRevision});await overview()
  if(projectId!==data.project_id)throw Error('Проект изменился.')
}
async function signedIn(p:Profile,message='Вход выполнен.'){
  switching=true
  profile=p;profileButton(p);render()
  try{await invoke('refresh');toast(message)}
  finally{switching=false;await overview()}
}
async function run(operation:string,accepted=false){
  if(inPreview()&&operation!=='upgrade')return
  if(!supports(data,'preload')&&['load_map','prelaunch'].includes(operation))return
  if(data.busy||data.blocked||pending||navigating){throw new Error('Дождитесь окончания операции.')}
  const projectId=data.project_id
  if(accepted&&intentProject!==projectId)return
  const joining=operation==='play'||operation==='load_map'
  if(joining){
    const s=playable()
    if(!s||!s.play)throw new Error('Проверьте запись на игру и назначенный сервер.')
    if(!accepted&&operation==='play')intentTarget={server:s.id,event:s.play.event,project:projectId}
    if(intentTarget?.project!==projectId||intentTarget.server!==s.id||intentTarget.event!==s.play.event)throw new Error('Назначение изменилось. Нажмите «Играть» ещё раз.')
  }
  if(joining||['prelaunch','repair','install'].includes(operation)){
    if(!profile){
      authorizedIntent=operation
      await connect(p=>{void signedIn(p).then(()=>projectId===data.project_id?run(operation):undefined).catch(fail)})
      return
    }
    if(!hasSteam(profile)){await openAccount();return}
    if(!data.settings.consent){
      authorizedIntent=operation
      intentProject=projectId
      show('Допуск к игре',`${consentText()}<div class="row end">${action('back','Отмена',undefined,'lite')}${action('accept','Разрешить и продолжить',undefined,'primary')}</div>`,'compact')
      return
    }
  }
  pending=true
  render()
  if(operation!=='auto')hide()
  try{
    const target=joining&&intentTarget?{server:intentTarget.server,event:intentTarget.event}:null
    const msg=await invoke<string>('perform',{operation,projectId,target})
    if(projectId!==data.project_id)return
    if(msg)toast(msg)
    if(joining||['prelaunch','repair','install'].includes(operation))reserveRelease()
  }catch(e){
    if(projectId===data.project_id&&(operation!=='auto'||profile)){
      const message=reasonText((e as {code?:string})?.code)
      if(message)toast(message,true);else fail(e)
    }
  }finally{
    pending=false
    if(projectId===data.project_id)await inspect()
    await overview()
  }
}
const maintenance:Record<string,string[]> = {
  clean:['Очистить кеш','Удалим файлы, которые больше не нужны ни одному проекту. Незавершённые загрузки сохранятся.','Очистить'],
  restore:["Восстановить игру","Вернуть штатные файлы игры.","Восстановить"],
  steam:["Проверка игры","Steam проверит файлы Garry’s Mod.","Открыть Steam"],
  repair:['Восстановление клиента','Все пакеты и установленные ресурсы будут прочитаны и проверены. Отсутствующие и повреждённые файлы загрузятся заново.','Начать'],
  upgrade:['Обновить лаунчер','Проверить наличие подписанного обновления. Если новая версия доступна, установщик перезапустит приложение.','Проверить']
}
async function handle(id:string,node:HTMLElement){
  if(!data&&id!=='home')return
  if(id.startsWith('project-')){
    const projectId=id.slice(8)
    if(navigating||switching||!data.projects.some(p=>p.project_id===projectId))return
    hide()
    if(projectId===data.project_id)return
    navigating=true
    try{await invoke('select_project',{projectId})}
    finally{navigating=false;await overview()}
    return
  }
  if(maintenance[id]){
    const [title,copy,button]=maintenance[id]
    confirmAction(title,copy,button,'run/'+id)
    return
  }
  if(id.startsWith('run/')){await run(id.slice(4));return}
  switch(id){
    case 'library':library();break
    case 'downloads':downloads(data);break
    case 'home':hide();await invoke('refresh');await overview();await inspect();return
    case 'login':case 'login-microsoft':
      if(!profile&&!accountLocked())await connect(p=>{void signedIn(p).catch(fail)},id==='login'?'steam':'microsoft')
      break
    case 'link-microsoft':case 'link-steam':case 'unlink-microsoft':case 'unlink-steam':
    case 'confirm-unlink-microsoft':case 'confirm-unlink-steam':{
      if(!profile?.links_enabled||accountLocked())return
      const provider=otherProvider(profile)
      const unlink=!id.startsWith('link-')
      if(!id.endsWith('-'+provider)||!!profile.providers?.includes(provider)!==unlink)return
      if(id.startsWith('unlink-')){confirmUnlink(profile,provider);return}
      await connect(p=>{void signedIn(p,unlink?'Привязка удалена.':'Способ входа добавлен.').catch(fail)},provider,unlink?'unlink':'link')
      break
    }
    case 'logout':
      if(accountLocked()||!profile)return
      hide()
      switching=true
      try{
        await invoke('logout')
        profile=null
      }catch(e){
        profile=await invoke<Profile|null>('profile').catch(()=>null)
        fail(e)
      }finally{
        profileButton(profile);scheduled.clear();intentTarget=null
        await invoke('refresh').catch(fail);switching=false;await overview()
      }
      break
    case 'account':await openAccount();break
    case 'install':await run('install');break
    case 'play':await run('play');break
    case 'load-map':{
      const s=playable()
      if(!s?.play)return
      intentTarget={server:s.id,event:s.play.event,project:data.project_id}
      confirmAction('Загрузить карту заранее','GMod подключится к выбранному серверу и загрузит карту. Вы займёте место. После загрузки нажмите «Играть» в игре или лаунчере в течение двух минут. Для этого запуска Workshop отключён.','Загрузить карту','run/load_map')
      break
    }
    case 'enter-map':
      if(data.operation?.project_id===data.project_id)await invoke('enter_map',{projectId:data.project_id,operationId:data.operation.operation_id})
      await overview();break
    case 'prelaunch':
      confirmAction('Быстрый вход','Steam откроет GMod без загрузки подписок Workshop. Дождитесь главного меню и вернитесь в лаунчер. Подключение начнётся только по кнопке «Войти».','Запустить','run/prelaunch')
      break
    case 'join-help':
      if(data.connect&&data.activity==='connecting')show('Вход из меню',`<p>Подтвердите подключение в Steam. Если игра осталась в меню, закройте её и повторите вход.</p><p>Если допуск истёк, отмените вход и повторите попытку через лаунчер.</p>${action('back','Закрыть',undefined,'lite')}`,'compact')
      break
    case 'accept':{
      if(intentProject!==data.project_id||!modal().open)return
      const intent=authorizedIntent
      // Saving consent publishes a new snapshot before the IPC reply. The
      // explicit action owns this release even if the player closes the form.
      reserveRelease()
      node.setAttribute('disabled','')
      try{await save({...data.settings,consent:true})}
      catch(e){if(node.isConnected&&modal().open)fail(e);return}
      finally{node.removeAttribute('disabled')}
      if(!node.isConnected||!modal().open||intent!==authorizedIntent)return
      hide()
      await run(intent,true)
      break
    }
    case 'cancel-download':
      if(node.dataset.owner===data.operation?.project_id&&node.dataset.operation===data.operation?.operation_id)
        await invoke('cancel',{projectId:node.dataset.owner,operationId:node.dataset.operation})
      break
    case 'end-remote':case 'cancel':{
      if(!data.operation?.can_cancel)return
      if(id==='end-remote'?(node.dataset.owner!==data.operation.project_id||node.dataset.operation!==data.operation.operation_id||data.operation.progress):data.operation.project_id!==data.project_id)return
      const token={projectId:data.operation.project_id,operationId:data.operation.operation_id}
      if(id==='end-remote'||inSession()){
        ending=token
        confirmAction('Завершить сессию','Допуск на сервер будет отозван. Garry’s Mod останется открыт.','Завершить','end','danger')
      }else await invoke('cancel',token)
      break
    }
    case 'end':{
      hide()
      const token=ending
      ending=null
      if(token&&token.projectId===data.operation?.project_id&&token.operationId===data.operation.operation_id&&data.operation.can_cancel)
        await invoke('cancel',token)
      break
    }
    case 'remove':
      confirmAction('Удалить файлы проекта',`Удалим установку «${current(data)?.name}» и отключим её автообновление. Настройки модулей, общий кеш и другие проекты сохранятся.`,'Удалить','run/remove','danger')
      break
    case 'servers':serverList(data);break
    case 'select':{
      const list=$('.modal-inner',modal())
      list.setAttribute('aria-busy','true')
      for(const row of list.querySelectorAll<HTMLButtonElement>('[data-server]'))row.disabled=true
      try{
        await save({...data.settings,server:node.dataset.server!})
        if(list.isConnected&&modal().open)hide()
      }catch(e){
        if(list.isConnected&&modal().open){serverList(data);fail(e)}
      }
      break
    }
    case 'news':case 'patchnotes':feed(data,id);break
    case 'reload':
      if(modal().className==='library')hide()
      node.setAttribute('disabled','')
      try{await invoke('refresh')}finally{node.removeAttribute('disabled');await overview();await inspect()}
      break
    case 'discord':preferences(data,'discord',profile?.staff,inPreview());break
    case 'settings':preferences(data,inPreview()?'download':'general',profile?.staff,inPreview());break
    case 'tab':setTab(node.dataset.tab!);if(node.dataset.tab==='modules')await showModules();break
    case 'save':{
      const s=readSettings(data.settings)
      if(!s)return
      const changed=JSON.stringify(s.graphics)!==JSON.stringify(data.settings.graphics)
      const form=$('#preferences')
      if(changed)reserveRelease(s)
      node.setAttribute('disabled','')
      try{await save(s,changed?$('#module-list',form).dataset.revision:undefined)}
      catch(e){
        if(form.isConnected&&modal().open)$('#form-error',form).textContent=playerMessage(e)
        return
      }finally{node.removeAttribute('disabled')}
      if(!form.isConnected||!modal().open)return
      hide()
      if(changed)await run('install')
      else toast('Настройки сохранены.')
      break
    }
    case 'reset-steam':case 'choose':{
      const form=$('#preferences'),projectId=data.project_id
      const visible=()=>form.isConnected&&modal().open&&data.project_id===projectId
      if(changedModules(form).length){
        $('#form-error',form).textContent='Сохраните или отмените выбор модулей перед сменой папки Steam.'
        return
      }
      const controls=form.querySelectorAll<HTMLButtonElement>('[data-action="choose"],[data-action="reset-steam"],[data-action="save"],[data-tab="modules"]')
      if([...controls].some(b=>b.disabled))return
      for(const b of controls)b.disabled=true
      modal().querySelector('#dialog-status')?.remove()
      try{
        if(!await invoke<boolean>('choose_steam',{reset:id==='reset-steam',projectId}))return
        if(data.project_id!==projectId)return
        if(visible()){
          // A pending module reply belongs to the previously checked game.
          const empty=document.createElement('div')
          empty.id='module-list'
          empty.textContent='Проверяем обновления…'
          $('#module-list',form).replaceWith(empty)
          $('#module-issue',form).textContent=''
        }
        const result=await inspect(visible)
        if(result&&visible()){
          if(result.game)toast('Путь к игре проверен.')
          else toast('Проверьте установку Garry’s Mod и папку Steam.',true)
        }
      }catch(e){if(visible())fail(e)}
      finally{for(const b of controls)b.disabled=false}
      break
    }
    case 'diagnostics':{
      if(!profile?.staff){
        const options=['restore','repair','clean','steam','upgrade']
        const labels=['Вернуть файлы Steam','Восстановить файлы проекта','Очистить кеш','Проверить в Steam','Обновить лаунчер']
        if(local?.installed||local?.resumable){options.push('remove');labels.push('Удалить файлы проекта')}
        show('Восстановление','<p>Закройте игру перед проверкой файлов.</p><div class="tools">'+options.map((op,i)=>action(op,labels[i],undefined,'lite',data.busy||data.blocked||data.recovery==='restoring'||op==='remove'&&(data.menu||recovering())?'disabled':'')).join('')+'</div>','compact')
        break
      }
      show('Диагностика','<p>Проверяем Steam, пакеты и видеодрайвер…</p>','pending')
      const progress=$('.modal-inner',modal()),projectId=data.project_id
      const visible=()=>progress.isConnected&&modal().open&&profile?.staff&&projectId===data.project_id
      try{
        const d=await invoke<Info>('diagnostics',{extended:true,projectId})
        if(visible())diagnostics(data,d)
      }catch(e){
        if(!visible())return
        hide()
        fail(e)
      }
      break
    }
    case 'report':if(profile?.staff)report();break
    case 'send':{
      if(!profile?.staff)return
      const owner=profile,projectId=data.project_id
      const visible=()=>node.isConnected&&modal().open&&owner===profile&&projectId===data.project_id
      node.setAttribute('disabled','')
      try{
        await invoke('report',{code:$<HTMLSelectElement>('#issue').value})
        if(visible()){hide();toast('Код ошибки передан на сайт.')}
      }catch(e){if(visible())fail(e)}
      finally{node.removeAttribute('disabled')}
      break
    }
  }
}
init(handle,()=>{if(data?.operation)toast('Лаунчер свёрнут до завершения операции.');return true})
const pause=()=>document.body.classList.toggle('sleep',document.hidden||!document.hasFocus())
document.addEventListener('visibilitychange',pause);window.addEventListener('blur',pause);window.addEventListener('focus',pause)
async function start(){
  await listen<string>('release-notes',({payload})=>toast(payload))
  await listen('change',()=>void overview().catch(fail))
  await listen<Progress>('progress',({payload})=>{
    if(!data)return
    const result=receive(data,payload)
    if(result==='refresh')void overview().catch(fail)
    if(result==='render')footer()
  })
  const user=invoke<Profile|null>('profile').then(p=>{profile=p;profileButton(profile)}).catch(e=>{profileButton(null);fail(e)})
  await overview()
  await user
  initialized=true
  await overview()
}
void start().catch(fail)

async function showModules(){
  const list=$('#module-list')
  if(list.dataset.loaded)return
  if(!hasSteam(profile)){list.textContent='Войдите через Steam, чтобы настроить модули.';return}
  if(!selected(data)?.release){list.textContent='Игровые ресурсы пока недоступны.';return}
  list.dataset.loaded='pending'
  try{
    const {rows,revision}=await invoke<{rows:ModuleInfo[],revision:string}>('modules',{projectId:data.project_id})
    if(!list.isConnected||!modal().open)return
    moduleList(list,rows,data.busy||!!data.blocked||data.menu||recovering())
    list.dataset.revision=revision
    list.dataset.loaded='1'
  }catch{
    if(!list.isConnected||!modal().open)return
    delete list.dataset.loaded
    list.textContent='Не удалось получить модули. Проверьте вход и подключение и откройте вкладку ещё раз.'
  }
}
