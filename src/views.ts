import { $,action,esc,ib,icon,hide,integer,size,show } from './ui'
import {supports,type Project} from './project'
import type {Operation,Outcome} from './downloads'

export type Settings={
  server:string,display:'default'|'windowed'|'fullscreen',auto_update:boolean,prelaunch:boolean,minimize:boolean,discord:boolean,interval_secs:number,consent:boolean,cache_mib:number,
  graphics:{modules:Record<string,boolean>},limits:{connections:number,kib_per_sec:number}
}
export type Server={id:string,session_title?:string,state:string,age:number,players:number|null,capacity:number|null,release:string|null,play?:{kind:'participant'|'admin'|'gm',event:number,title?:string}|null}
type Post={kind:string,title:string,slug:string}
export type Progress={project_id:string,operation_id:string,sequence:number,phase:string,done:number,total:number,bytes_per_sec:number,remaining:number,eta_secs:number|null}
type Config={news:Post[],servers:Server[],discord:{interval_secs:number},maintenance:boolean,updater:boolean}
export type Overview={project_id:string,projects:Project[],operation:Operation|null,outcome?:Outcome|null,blocked?:boolean,
  config:Config|null,problem:string|null,recovery:'idle'|'restoring'|'failed',discord:string,activity:'launcher'|'updating'|'connecting'|{playing:{started:number}},label:string,settings:Settings,busy:boolean,version:string,progress:Progress|null,menu:boolean,connect:boolean,mapStage:'loading'|'ready'|'entering'|null}
type Game={branch:string,build:string}
export type Health={game:boolean,installed:boolean,problem:string|null,updater:boolean,code?:string|null,release?:string|null,resumable?:boolean}
type JoinTimes={normal:number|null,menu:number|null,map:number|null,preparation:number|null}
export type Info={joins?:JoinTimes,game:Game|null,installed:[number,string]|null,problem:string|null,game_running:boolean|null,free:number|null,
  release_keys:number,package_keys:number,updater:boolean,cache?:number,timings:[string,number][],gpu_error:string|null,vulkan:{name:string,api:string,driver:string,supported:boolean,missing:string[]}[]|null}
export const discord:Record<string,string>={unconfigured:'Ожидает настройки проекта',disabled:'Отключено',connected:'Подключено',rejected:'Discord отклонил запрос',searching:'Поиск приложения'}
export const phases:Record<string,string>={prepare:'Проверяем обновления',restore:'Восстанавливаем файлы',prelaunch:'Запускаем игру через Steam',launcher:'Обновляем лаунчер',verify:'Проверяем файлы',download:'Загружаем ресурсы',install:'Устанавливаем ресурсы',inspect:'Проверяем ресурсы',activate:'Подготавливаем игру',commit:'Сохраняем изменения',ready:'Файлы готовы'}
const states:Record<string,string>={OFFLINE:'Не в сети',LOBBY:'Лобби',GM_GAME:'В игре',MAINTENANCE:'Технические работы'}
export const isOnline=(s:Server)=>s.age<60&&(s.state==='LOBBY'||s.state==='GM_GAME')
export const canJoin=(s:Server)=>isOnline(s)&&!!s.play&&(
    s.play.kind==='participant'?Number.isSafeInteger(s.play.event)&&s.play.event>0
    :(s.play.kind==='admin'||s.play.kind==='gm')&&s.play.event===0)
export function playInfo(s:Server){
  if(!canJoin(s))return ''
  const p=s.play!
  return p.kind==='admin'?'Администратор':p.kind==='gm'?'Ведущий игры':'Место подтверждено'
}
export function selected(o:Overview){
  const servers=o.config?.servers||[]
  const chosen=servers.find(s=>s.id===o.settings.server)
  return chosen&&canJoin(chosen)?chosen:servers.find(canJoin)||chosen||servers.find(isOnline)||servers[0]
}
function counts(s:Server){
  return s.players!=null&&s.capacity!=null&&s.capacity>0&&s.players<=s.capacity&&s.age<60
    ?`<span class="count">${icon('users',17)}<b>${s.players}</b> / ${s.capacity}</span>`:''
}
const sessions=(o:Overview)=>(o.config?.servers||[]).filter(canJoin)
const standby=(s:Server)=>!s.play?.title?.trim()&&s.session_title==='sleeping'
const gameName=(s:Server)=>standby(s)?'Резервная сессия':s.play?.title?.trim()||s.session_title?.trim()||(s.state==='OFFLINE'?'Нет связи':'Нет активной сессии')
export function serverRow(o:Overview,signedIn=true){
  const s=selected(o), picker=signedIn&&sessions(o).length>1
  const name=s?gameName(s):o.problem?'Сервис клиента недоступен':o.config?'Нет активной сессии':'Поиск игры…'
  const description=s?(signedIn&&playInfo(s))||states[s.state]||'Нет статуса':o.problem?'Проверьте подключение':'GrailWar'
  const content=`<i class="led ${s&&isOnline(s)?'online':o.problem||s?'offline':''}"></i>
    <div><b class="ellipsis" title="${esc(name)}">${esc(name)}</b><span class="ellipsis">${esc(description)}</span></div>
    ${s?counts(s):''}`
  return picker?`<button type="button" data-action="servers" class="selected" title="Выбрать сессию">${content}${icon('down',17)}</button>`
    :`<div class="selected">${content}</div>`
}
export function serverList(o:Overview){
  const items=sessions(o)
  if(items.length<=1){hide();return}
  const warning=o.problem?`<p class="problem">Проверьте подключение.</p>`:''
  show('Выбор сессии',`${warning}
    ${items.map((s,i)=>`<button class="server-item" data-action="select" data-server="${esc(s.id)}" ${o.busy||o.blocked||o.menu?'disabled':''}>
      <i class="led online"></i><div class="fill"><b>${esc(gameName(s))}</b><span>${esc(playInfo(s))}${standby(s)?' · № '+(i+1):''}</span></div>
      ${counts(s)}${selected(o)?.id===s.id?icon('check'):''}</button>`).join('')}
    <div class="row end wrap">${action('page/status','Статус проекта','external','link')}${action('reload','Обновить','refresh','lite')}</div>`,'servers')
}
export function feed(o:Overview,kind:string){
  const rows=o.config?.news.filter(p=>p.kind===kind)||[]
  const title=kind==='news'?'Новости':'Обновления'
  show(title,`${rows.length===0?`<p>${o.problem?'Лента сайта сейчас недоступна.':o.config?'Публикаций пока нет.':'Загружаем публикации…'}</p>`:''}
    ${rows.map(p=>`<button class="story" data-action="page/${kind}" data-slug="${esc(p.slug)}"><span>${esc(p.title)}</span>${icon('external')}</button>`).join('')}
    <div class="row end">${action('page/'+kind,'Вся лента на сайте','external','link')}${action('reload','Обновить','refresh','lite')}</div>`,kind,'GrailWar')
}
const desc=(title:string,text:string)=>`<div><b>${esc(title)}</b><small>${esc(text)}</small></div>`
const toggle=(field:string,item:boolean,title:string,text:string)=>`<label class="pref switch">${desc(title,text)}<input type="checkbox" name="${field}" ${item?'checked':''}></label>`
const number=(field:string,item:number,title:string,text:string,min:number,max:number)=>`<label class="pref">${desc(title,text)}<input type="number" step="1" required name="${field}" value="${item}" min="${min}" max="${max}"></label>`
export const privacy='Для допуска к игре GrailWar связывает Steam ID со случайным идентификатором установки и, если доступен, хешем UUID устройства. Исходный UUID не отправляется. Записи без активности удаляются через 90 дней, кроме действующих блокировок.'
export function consentText(){
  return `<p>${esc(privacy)}</p><p>Эти сведения помогают проверять допуск и разбирать ограничения. Согласие можно отозвать в настройках.</p>${action('page/legal','Документы проекта','external','link')}`
}
export function preferences(o:Overview,tab='general',staff=false,preview=false){
  const s=o.settings
  const tabs=[['general','Основные'],['modules','Модули'],['download','Загрузка'],['discord','Discord'],['privacy','Данные']]
  show('Настройки',`<form id="preferences">
    <nav class="tabs">${tabs.filter(([name])=>!preview||!['general','modules'].includes(name)).map(([name,t])=>action('tab',t,undefined,'',`data-tab="${name}"`)).join('')}</nav>
    <div class="panes">
    <div data-pane="general">
 <label class="pref"><b>Режим экрана</b><select name="display"><option value="default">Как в игре</option><option value="windowed" ${s.display==='windowed'?'selected':''}>В окне</option><option value="fullscreen" ${s.display==='fullscreen'?'selected':''}>Полный экран</option></select></label>
      ${toggle('auto_update',s.auto_update,'Автообновление','Готовить игровые файлы к запуску при входе и выходе обновлений.')}
      ${supports(o,'preload')?toggle('prelaunch',s.prelaunch,'Быстрый вход','При наличии места на игре запускать GMod до меню после автообновления. Workshop пропускается только на этот запуск. Вход на сервер по кнопке.'):''}
      ${toggle('minimize',s.minimize,'Сворачивать после входа','Лаунчер поддерживает игровую сессию в фоне.')}
      <div class="pref">${desc('Папка Steam','Определяется по реестру Windows или указывается вручную.')}<div class="row">${action('choose','Выбрать','folder','lite')}${ib('reset-steam','Вернуть автоопределение','refresh')}</div></div>
    </div>
    <div data-pane="modules"><div id="module-list"><small>Проверяем обновления…</small></div></div>
    <div data-pane="download">
      ${number('connections',s.limits.connections,'Одновременные загрузки','От 1 до 8 соединений.',1,8)}
      ${number('kib_per_sec',s.limits.kib_per_sec,'Лимит скорости, КиБ/с','0 снимает ограничение.',0,1048576)}
      ${number('cache_mib',s.cache_mib,'Кеш игровых ресурсов, МиБ','От 8 до 256 МиБ оперативной памяти.',8,256)}
    </div>
    <div data-pane="discord">
      ${toggle('discord',s.discord,'Discord Rich Presence','Показывать состояние, онлайн и время в игре. Не требуется для запуска.')}
      ${number('interval_secs',s.interval_secs,'Интервал обновления, с',`От 20 до 300. При 0 используется интервал проекта${o.config?' ('+o.config.discord.interval_secs+' с)':''}.`,0,300)}
      <small>Онлайн поступает с grailwar.ru и скрывается, если данным больше минуты. Лаунчер не получает ваш токен Discord.</small>
    </div>
    <div data-pane="privacy">
      <p>${esc(privacy)}</p>
      ${toggle('consent',s.consent,'Разрешаю регистрацию устройства','Требуется для установки защищённых пакетов и игровой сессии.')}
      ${action('page/legal','Документы проекта','external','link')}
    </div></div>
    <div id="module-issue" class="problem" role="alert"></div>
    <div id="form-error" class="problem" role="alert"></div>
    <div class="row between"><button type="button" data-action="diagnostics" class="link" ${preview?'hidden':''}>${icon('pulse',18)}${staff?"Диагностика":"Восстановление"}</button>
    <div class="row">${action('back','Отмена',undefined,'lite')}${action('save','Сохранить',undefined,'primary')}</div></div>
  </form>`,'settings')
  setTab(tab)
  $('#preferences').addEventListener('input',()=>{$('#form-error').textContent=''})
}
export function setTab(tab:string){
  document.querySelectorAll<HTMLElement>('[data-tab]').forEach(node=>node.classList.toggle('chosen',node.dataset.tab===tab))
  document.querySelectorAll<HTMLElement>('[data-pane]').forEach(node=>node.hidden=node.dataset.pane!==tab)
  $('#module-issue').hidden=tab!=='modules'
  $('.panes').scrollTop=0
}
export const changedModules=(form:HTMLElement)=>[...form.querySelectorAll<HTMLInputElement>('[data-module]:not(:disabled)')].filter(v=>v.checked!==v.defaultChecked)
export function readSettings(original:Settings){
  const form=$<HTMLFormElement>('#preferences')
  const first=form.querySelector('input:invalid')
  if(first){setTab(first.closest<HTMLElement>('[data-pane]')!.dataset.pane!);form.reportValidity();return}
  const values=new FormData(form)
  const n=(name:string)=>Number(values.get(name))
  const interval=n('interval_secs')
  if(interval>0&&interval<20){setTab('discord');$('#form-error').textContent='Укажите 0 или от 20 до 300 секунд.';return}
  const modules={...original.graphics.modules}
  const changes=changedModules(form)
  const issue=form.querySelector('#module-issue')?.textContent
  if(changes.length&&issue){setTab('modules');return}
  for(const field of changes)modules[field.dataset.module!]=field.checked
  return {...original,display:values.get('display') as Settings['display'],auto_update:values.has('auto_update'),prelaunch:values.has('prelaunch'),minimize:values.has('minimize'),discord:values.has('discord'),consent:values.has('consent'),
    cache_mib:n('cache_mib'),interval_secs:interval,graphics:{modules},limits:{connections:n('connections'),kib_per_sec:n('kib_per_sec')}}
}
export type ModuleInfo={
  id:string,name:string,description:string|null,icon:string|null,size:number,status:string|null,
  enabled:boolean,required:boolean,compatible:boolean,reason:string|null,dependencies:string[],conflicts:string[]|null
}
export function moduleList(list:HTMLElement,rows:ModuleInfo[],locked:boolean){
  const modules=new Map(rows.map(m=>[m.id,m]))
  const names=(ids:string[])=>ids.map(id=>modules.get(id)?.name).filter(Boolean).join(', ')
  const introduction=locked?'Закройте игру и дождитесь завершения операции, чтобы изменить модули.':
    'Изменения применятся при сохранении. Отключённые модули будут удалены с этого компьютера.'
  list.innerHTML=rows.length?`<small>${introduction}</small>`+rows.map(m=>{
    const disabled=locked||m.required||!m.compatible&&!m.enabled
    const hint=m.required?'Обязательный · отключить нельзя':m.enabled?'Включён':'Отключён'
    return `<label class="pref switch module">
      ${m.icon?`<img width="38" height="38" alt="" src="${esc(m.icon)}">`:''}
      <div class="fill"><b>${esc(m.name)} · ${size(m.size)}</b>
        ${m.description?`<p>${esc(m.description)}</p>`:''}
        <small><span data-state>${hint}</span> · ${esc(m.status||'Не установлен')}</small>
        <small class="${m.compatible?'':'gold'}">${m.compatible?'Совместим':esc(m.reason||'Не подходит для этой сборки игры.')}</small>
        ${m.dependencies.length?`<small>Требуется: ${esc(names(m.dependencies))}</small>`:''}
        ${m.conflicts?.length?`<small>Несовместим с: ${esc(names(m.conflicts))}</small>`:''}
      </div>
      <input type="checkbox" aria-label="${esc(m.name)}" data-module="${esc(m.id)}" ${m.required||m.enabled?'checked':''} ${disabled?'disabled':''}>
    </label>`
  }).join(''):'Нет доступных модулей.'
  if(!rows.length)return
  const fields=[...list.querySelectorAll<HTMLInputElement>('[data-module]')]
  const validate=()=>{
    const enabled=new Set(fields.filter(f=>f.checked).map(f=>f.dataset.module!))
    let issue=''
    for(const field of fields){
      const m=modules.get(field.dataset.module!)!
      if(!m.required)$('[data-state]',field.closest('label')!).textContent=field.checked?'Включён':'Отключён'
      if(!field.checked||issue)continue
      const missing=m.dependencies.filter(id=>!enabled.has(id))
      const conflicts=m.conflicts?.filter(id=>enabled.has(id))||[]
      if(!m.compatible)issue=`«${m.name}»: ${m.reason||'Модуль несовместим с игрой.'}`
      else if(missing.length)issue=`Для «${m.name}» включите: ${names(missing)}.`
      else if(conflicts.length)issue=`«${m.name}» несовместим с «${names(conflicts)}». Выберите один из модулей.`
    }
    $('#module-issue').textContent=issue
  }
  list.addEventListener('change',validate)
  validate()
}
function stat(label:string,v:unknown,tone=''){
  return `<div class="stat"><span>${esc(label)}</span><b class="selectable ${tone}">${esc(v)}</b></div>`
}
function joinStats(t?:JoinTimes){
  const ms=(n?:number|null)=>n==null?'Нет замера':integer(n)+' мс'
  const delta=t?.normal&&t.map!=null?(1-t.map/t.normal)*100:null
  const change=delta==null?'Нужны оба входа':delta===0?'Без изменений':(delta>0?'Меньше на ':'Больше на ')+Math.abs(delta).toFixed(1).replace('.',',')+'%'
  return `<h3>От «Играть» до входа в мир</h3><div class="stats">
    ${stat('Обычный запуск',ms(t?.normal))}${stat('Карта загружена заранее',ms(t?.map))}
    ${stat('Время ожидания',change,delta!=null&&delta>0?'good':'')}
    ${stat('Подготовка карты до клика',ms(t?.preparation))}
    ${stat('Запуск из меню GMod',ms(t?.menu))}</div>
    <small>Последние успешные входы в одну сессию на одной сборке. Сравнивайте одну и ту же карту. Предварительная загрузка считается отдельно.</small>`
}
export function diagnostics(o:Overview,d:Info){
  const g=d.game
  const disabled=o.busy||o.blocked||o.recovery==='restoring'?'disabled':''
  const installed=d.installed
  show('Диагностика',`<div class="stats">
    ${stat('GrailWar Launcher',o.version)}
    ${stat('Сайт GrailWar',o.problem|| (o.config?'Доступен':'Подключение…'),o.problem?'problem':'')}
    ${stat('Подписи выпусков',d.release_keys?'Доверенных ключей — '+d.release_keys:'Публичный ключ не настроен',d.release_keys?'good':'gold')}
    ${stat('Подписи модулей',d.package_keys?'Доверенных ключей — '+d.package_keys:'Нет доверенных ключей',d.package_keys?'good':'gold')}
    ${g?stat('Garry’s Mod',`${g.build} · ${g.branch} · x86-64${d.game_running?' · запущен':''}`):''}
    ${d.problem?stat('Установка',d.problem,'problem'):''}
    ${stat('Игровой клиент',installed?`${installed[1]} · выпуск №${installed[0]}`:'Выпуск не установлен')}
    ${d.free!=null?stat('Свободное место',size(d.free)):''}
    ${d.cache!=null?stat('Хранилище пакетов',size(d.cache)):''}
    ${stat('Discord',discord[o.discord]||'Недоступно')}
    ${d.vulkan?.map(v=>stat(v.name,`Vulkan ${v.api} · ${v.driver}`)+stat('Требования графики',v.supported?'Базовая проверка пройдена':v.missing.join(', '),v.supported?'good':'gold')).join('')||stat('Vulkan',d.gpu_error||'Нет доступных устройств')}
    ${d.timings.slice(-3).map(([k,t])=>stat(k,integer(t)+' мс')).join('')}
    </div>
    ${joinStats(d.joins)}
    <h3>Обслуживание</h3>
    <div class="tools">
      ${action('repair','Проверить и восстановить','shield','lite',disabled)}
      ${action('clean','Очистить кеш','trash','lite',disabled)}
      ${action('restore','Восстановить игру','refresh','lite',disabled)}
      ${action('steam','Проверить через Steam','steam','lite',disabled)}
      ${action('upgrade','Обновить лаунчер','download','lite',disabled)}
      ${installed?action('remove','Удалить файлы проекта','trash','lite',disabled|| (o.menu||o.recovery!=='idle'?'disabled':'')):''}
      ${action('report','Сообщить об ошибке','pulse','lite')}
    </div><div class="row end">${action('settings','Настройки','settings','link')}${action('diagnostics','Повторить проверку','refresh','lite')}</div>`,'diagnostics')
}
export function report(){
  show('Сообщить об ошибке',`<p>На grailwar.ru будут отправлены выбранный код проблемы и версия лаунчера. На сайте обращение сохраняется со Steam ID на 14 дней.</p>
    <label>Проблема<select id="issue">
    ${Object.entries({network:'Соединение с сайтом',startup:'Запуск игры',install:'Обновление файлов',steam:'Steam',discord:'Discord',graphics:'Графика',session:'Игровая сессия'}).map(([v,t])=>`<option value="${v}">${t}</option>`).join('')}</select></label>
    <div class="row end">${action('back','Отмена',undefined,'lite')}${action('send','Отправить','arrow','primary')}</div>`,'compact')
}
