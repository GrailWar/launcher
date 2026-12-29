import type {Health,Overview,Server} from './views'

// Cards describe navigation. Rust resolves the installed adapter and validates
// the signed assignment again when performing an action.
export type Project={
  project_id:string,game_id:string,adapter_id:string,name:string,game_name:string,
  state:'active'|'preview'|'maintenance',revision:number,cover:string,
  cover_hash?:string|null,capabilities:string[]
}
export const fallback:Project[]=[
  {project_id:'grailwar',name:'GrailWar',game_id:'gmod',adapter_id:'gmod',game_name:'Garry’s Mod',state:'active',cover:'grailwar',revision:1,capabilities:['legacy','workshop','preload']},
  {project_id:'enua',name:'Enua',game_id:'minecraft-java',adapter_id:'minecraft-java',game_name:'Minecraft Java Edition',state:'preview',cover:'enua',revision:1,capabilities:[]}
]
export const current=(data:Overview)=>data.projects.find(p=>p.project_id===data.project_id)
export const supports=(data:Overview,key:string)=>current(data)?.capabilities.includes(key)??false
export const hasSession=(data:Overview)=>supports(data,'legacy')||supports(data,'sessions')
export function unavailable(p?:Project){
  if(!p)return {label:'Нет доступных проектов',description:'Проверьте подключение и доступ к библиотеке.',action:'reload',button:'Обновить'}
  if(p.state==='maintenance')return {label:'Технические работы',description:'Сейчас сервер недоступен. Попробуйте подключиться позже.',action:'reload',button:'Проверить доступ'}
  if(p.state==='preview'||p.adapter_id==='minecraft-java')return {label:'В разработке',description:`О запуске сервера ${p.name} расскажем в новостях GrailWar.`,action:'news',button:'Новости GrailWar'}
  if(p.adapter_id!=='gmod'||p.game_id!=='gmod')return {label:'Обновите лаунчер',description:'Для этой игры требуется более новая версия GrailWar Launcher.',action:'upgrade',button:'Проверить обновления'}
  if(!p.capabilities.includes(p.project_id==='grailwar'?'legacy':'assignment'))return {label:'Выпуск готовится',description:'Игровые файлы пока недоступны для установки.',action:'reload',button:'Проверить доступ'}
}

export function installation(data:Overview,local:Health|undefined,s?:Server){
  if(!local||!s?.release||data.problem||data.config?.maintenance||s.state==='MAINTENANCE'||data.menu)return
  if(local.code==='install'||(local.game&&data.outcome?.code==='install'))return {action:'repair',label:'Восстановить'}
  if(!local.game)return
  if(local.resumable)return {action:'install',label:'Продолжить'}
  if(!local.installed)return {action:'install',label:'Установить'}
  if(local.release&&s.release!==local.release)return {action:'install',label:'Обновить'}
}

const reasons:Record<string,string>={
  cancelled:'Операция отменена.',busy:'Дождитесь завершения операции или закройте игру.',
  access:'Проверьте вход и доступ к проекту.',selection:'Назначение изменилось. Обновите список серверов.',
  network:'Не удалось связаться с сайтом. Проверьте подключение.',storage:'Освободите место на диске и продолжите загрузку.',
  steam:'Проверьте установку Garry’s Mod и папку Steam в настройках.',unsupported:'Эта сборка игры не поддерживается. Проверьте обновления в Steam.',
  download:'Не удалось загрузить файлы. Проверьте подключение и продолжите загрузку.',
  recovery:'Закройте игру и повторите восстановление файлов.',update:'Проверьте обновления лаунчера.',
  session:'Не удалось подключиться. Проверьте доступ к игре и повторите вход.',
  install:'Не удалось подготовить файлы. Закройте игру и выполните проверку.',
}
export const reasonText=(code?:string|null)=>code&&Object.hasOwn(reasons,code)?reasons[code]:''
