import { $,action,esc,ib,icon,hide,integer,size,show } from '../../shared/ui'

export type Settings={
  server:string,auto_update:boolean,prelaunch:boolean,minimize:boolean,discord:boolean,interval_secs:number,consent:boolean,cache_mib:number,
  graphics:{dxvk:boolean,cef:boolean},limits:{connections:number,kib_per_sec:number}
}
export type Server={id:string,session_title?:string,address:string,state:string,age:number,players:number|null,capacity:number|null,channel:string,generation?:number,play?:{kind:'participant'|'admin'|'gm',event:number,title?:string}|null}
type Post={kind:string,title:string,slug:string}
export type Progress={phase:string,done:number,total:number,bytes_per_sec:number,remaining:number,eta_secs:number|null}
type Config={news:Post[],servers:Server[],discord:{interval_secs:number},maintenance:boolean,dxvk:boolean,cef:boolean,gmod_builds:string[]|null,updater:string}
export type Overview={config:Config|null,problem:string|null,discord:string,activity:'launcher'|'updating'|'connecting'|{playing:{started:number}},label:string,settings:Settings,busy:boolean,version:string,progress:Progress|null,menu:boolean,connect:string|null,mapStage:'loading'|'ready'|'entering'|null}
type Game={steam:string,branch:string,directory:string,build:string}
type JoinTimes={normal:number|null,menu:number|null,map:number|null,preparation:number|null}
export type Info={joins?:JoinTimes,game:Game|null,installed:[number,string]|null,problem:string|null,game_running:boolean|null,free:number|null,
  release_keys:number,updater:boolean,cache?:number,timings:[string,number][],gpu_error:string|null,vulkan:{name:string,api:string,driver:string,supported:boolean,missing:string[]}[]|null}
export const discord:Record<string,string>={unconfigured:'Ожидает настройки проекта',disabled:'Отключено',connected:'Подключено',rejected:'Discord отклонил запрос',searching:'Поиск приложения'}
export const phases:Record<string,string>={prepare:'Проверяем готовность',prelaunch:'Ждём запуска GMod в Steam',launcher:'Обновляем лаунчер',verify:'Проверяем пакеты',download:'Загружаем файлы',install:'Устанавливаем ресурсы',inspect:'Сверяем содержимое',activate:'Активируем выпуск',ready:'Клиент подготовлен'}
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
const gameName=(s:Server)=>s.play?.title?.trim()||s.session_title?.trim()||(s.state==='OFFLINE'?'Нет связи':'Нет активной сессии')
export function serverRow(o:Overview){
  const s=selected(o), picker=sessions(o).length>1
  const name=s?gameName(s):o.problem?'Сервис клиента недоступен':o.config?'Нет активной сессии':'Поиск игры…'
  const description=s?playInfo(s)||states[s.state]||'Нет статуса':o.problem?'Проверьте подключение':'GrailWar'
  const content=`<i class="led ${s&&isOnline(s)?'online':o.problem||s?'offline':''}"></i>
    <div><b class="ellipsis" title="${esc(name)}">${esc(name)}</b><span class="ellipsis">${esc(description)}</span></div>
    ${s?counts(s):''}`
  return picker?`<button type="button" data-action="servers" class="selected" title="Выбрать сессию">${content}${icon('down',17)}</button>`
    :`<div class="selected">${content}</div>`
}
export function serverList(o:Overview){
  const items=sessions(o)
  if(items.length<=1){hide();return}
  const warning=o.problem?`<p class="problem">${esc(o.problem)}</p>`:''
  show('Выбор сессии',`${warning}
    ${items.map((s,i)=>`<button class="server-item" data-action="select" data-server="${esc(s.id)}" ${o.busy?'disabled':''}>
      <i class="led online"></i><div class="fill"><b>${esc(gameName(s))}</b><span>${esc(playInfo(s))}${gameName(s)==='sleeping'?' · № '+(i+1):''}</span></div>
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
export function preferences(o:Overview,tab='general'){
  const s=o.settings
  const allowed=(on?:boolean)=>on===undefined?'Нужна связь с сайтом.':on?'Сайт разрешает проверенную версию.':'Отключено владельцем проекта.'
  const tabs=[['general','Основные'],['graphics','Графика'],['download','Загрузка'],['discord','Discord'],['privacy','Данные']]
  show('Настройки',`<form id="preferences">
    <nav class="tabs">${tabs.map(([name,t])=>action('tab',t,undefined,'',`data-tab="${name}"`)).join('')}</nav>
    <div class="panes">
    <div data-pane="general">
      ${toggle('auto_update',s.auto_update,'Автообновление','Готовить игровые файлы к запуску при входе и выходе обновлений.')}
      ${toggle('prelaunch',s.prelaunch,'Быстрый вход','При наличии места на игре запускать GMod до меню после автообновления. Workshop пропускается только на этот запуск. Вход на сервер по кнопке.')}
      ${toggle('minimize',s.minimize,'Сворачивать после входа','Лаунчер поддерживает игровую сессию в фоне.')}
      <div class="pref">${desc('Папка Steam','Определяется по реестру Windows или указывается вручную.')}<div class="row">${action('choose','Выбрать','folder','lite')}${ib('reset-steam','Вернуть автоопределение','refresh')}</div></div>
    </div>
    <div data-pane="graphics">
      ${toggle('dxvk',s.graphics.dxvk,'DXVK · Vulkan',allowed(o.config?.dxvk)+' Требуется совместимая видеокарта и драйвер.')}
      ${toggle('cef',s.graphics.cef,'Обновлённый CEF',allowed(o.config?.cef)+' Для встроенных веб-интерфейсов GMod.')}
      <small>Параметры применяются при следующей установке или запуске. Штатные библиотеки восстанавливаются в диагностике.</small>
    </div>
    <div data-pane="download">
      ${number('connections',s.limits.connections,'Одновременные загрузки','От 1 до 8 соединений.',1,8)}
      ${number('kib_per_sec',s.limits.kib_per_sec,'Лимит скорости, КиБ/с','0 снимает ограничение.',0,1048576)}
      ${number('cache_mib',s.cache_mib,'Кеш GWP в игре, МиБ','От 8 до 256 МиБ оперативной памяти.',8,256)}
    </div>
    <div data-pane="discord">
      ${toggle('discord',s.discord,'Discord Rich Presence','Показывать состояние, онлайн и время в игре. Не требуется для запуска.')}
      ${number('interval_secs',s.interval_secs,'Интервал обновления, с',`От 20 до 300. При 0 используется интервал проекта${o.config?' ('+o.config.discord.interval_secs+' с)':''}.`,0,300)}
      <div class="pref">${desc('Состояние интеграции',discord[o.discord]||'Нет данных')}${icon('discord',28)}</div>
      <small>Онлайн поступает с grailwar.ru и скрывается, если данным больше минуты. Лаунчер не получает ваш токен Discord.</small>
    </div>
    <div data-pane="privacy">
      <p>${esc(privacy)}</p>
      ${toggle('consent',s.consent,'Разрешаю регистрацию устройства','Требуется для установки защищённых пакетов и игровой сессии.')}
      ${action('page/legal','Документы проекта','external','link')}
    </div></div>
    <div id="form-error" class="problem" role="alert"></div>
    <div class="row between"><button type="button" data-action="diagnostics" class="link">${icon('pulse',18)}Диагностика</button>
    <div class="row">${action('back','Отмена',undefined,'lite')}${action('save','Сохранить',undefined,'primary')}</div></div>
  </form>`,'settings')
  setTab(tab)
  $('#preferences').addEventListener('input',()=>{$('#form-error').textContent=''})
}
export function setTab(tab:string){
  document.querySelectorAll<HTMLElement>('[data-tab]').forEach(node=>node.classList.toggle('chosen',node.dataset.tab===tab))
  document.querySelectorAll<HTMLElement>('[data-pane]').forEach(node=>node.hidden=node.dataset.pane!==tab)
}
export function readSettings(original:Settings){
  const form=$<HTMLFormElement>('#preferences')
  const first=form.querySelector('input:invalid')
  if(first){setTab(first.closest<HTMLElement>('[data-pane]')!.dataset.pane!);form.reportValidity();return}
  const values=new FormData(form)
  const n=(name:string)=>Number(values.get(name))
  const interval=n('interval_secs')
  if(interval>0&&interval<20){setTab('discord');$('#form-error').textContent='Укажите 0 или от 20 до 300 секунд.';return}
  return {...original,auto_update:values.has('auto_update'),prelaunch:values.has('prelaunch'),minimize:values.has('minimize'),discord:values.has('discord'),consent:values.has('consent'),
    cache_mib:n('cache_mib'),interval_secs:interval,graphics:{dxvk:values.has('dxvk'),cef:values.has('cef')},limits:{connections:n('connections'),kib_per_sec:n('kib_per_sec')}}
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
  const disabled=o.busy?'disabled':''
  const installed=d.installed
  show('Диагностика',`<div class="stats">
    ${stat('GrailWar Launcher',o.version)}
    ${stat('Сайт GrailWar',o.problem|| (o.config?'Доступен':'Подключение…'),o.problem?'problem':'')}
    ${stat('Подписи выпусков',d.release_keys?'Доверенных ключей — '+d.release_keys:'Публичный ключ не настроен',d.release_keys?'good':'gold')}
    ${g?stat('Garry’s Mod',`${g.build} · ${g.branch} · x86-64${d.game_running?' · запущен':''}`):''}
    ${d.problem?stat('Установка',d.problem,'problem'):''}
    ${g?stat('Каталог игры',g.directory)+stat('Steam',g.steam):''}
    ${stat('Игровой клиент',installed?`${installed[1]} · выпуск №${installed[0]}`:'Выпуск не установлен')}
    ${d.free!=null?stat('Свободное место',size(d.free)):''}
    ${d.cache!=null?stat('Хранилище пакетов',size(d.cache)):''}
    ${stat('Discord',discord[o.discord]||'Недоступно')}
    ${d.vulkan?.map(v=>stat(v.name,`Vulkan ${v.api} · ${v.driver}`)+stat('Требования DXVK',v.supported?'Базовая проверка пройдена':v.missing.join(', '),v.supported?'good':'gold')).join('')||stat('Vulkan',d.gpu_error||'Нет доступных устройств')}
    ${d.timings.slice(-3).map(([k,t])=>stat(k,integer(t)+' мс')).join('')}
    </div>
    ${joinStats(d.joins)}
    <h3>Обслуживание</h3>
    <div class="tools">
      ${action('repair','Проверить и восстановить','shield','lite',disabled)}
      ${action('clean','Очистить кеш','trash','lite',disabled)}
      ${action('restore','Вернуть графику и CEF','refresh','lite',disabled)}
      ${action('steam','Проверить через Steam','steam','lite',disabled)}
      ${action('upgrade','Обновить лаунчер','download','lite',disabled)}
      ${action('report','Сообщить об ошибке','pulse','lite')}
    </div><div class="row end">${action('settings','Настройки','settings','link')}${action('diagnostics','Повторить проверку','refresh','lite')}</div>`,'diagnostics')
}
export function report(){
  show('Сообщить об ошибке',`<p>На grailwar.ru будут отправлены выбранный код проблемы и версия лаунчера. На сайте обращение сохраняется со Steam ID на 14 дней.</p>
    <label>Проблема<select id="issue">
    ${Object.entries({network:'Соединение с сайтом',startup:'Запуск игры',install:'Обновление файлов',steam:'Steam',discord:'Discord',graphics:'Графика или CEF',session:'Игровая сессия'}).map(([v,t])=>`<option value="${v}">${t}</option>`).join('')}</select></label>
    <div class="row end">${action('back','Отмена',undefined,'lite')}${action('send','Отправить','arrow','primary')}</div>`,'compact')
}
