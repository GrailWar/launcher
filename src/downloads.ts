import {$,esc,html,icon,modal,show,size,duration,action} from './ui'
import {phases,type Overview,type Progress} from './views'
import {reasonText} from './project'

export type Operation={project_id:string,operation_id:string,sequence:number,kind:string,can_cancel:boolean,progress:Progress|null}
export type Outcome={project_id:string,operation_id:string,code:string,progress:Progress|null}

export function receive(data:Overview,event:Progress){
  const op=data.operation
  if(!op||op.operation_id!==event.operation_id||op.project_id!==event.project_id||
    !Number.isSafeInteger(event.sequence)||event.sequence<=op.sequence)return 'ignore'
  if(event.sequence!==op.sequence+1)return 'refresh'
  op.sequence=event.sequence
  op.progress=event
  if(op.project_id===data.project_id)data.progress=event
  return 'render'
}

function meter(p:Progress){
  const files=p.phase==='download'||p.phase==='launcher'
  const percent=p.total?Math.min(100,Math.floor(p.done/p.total*100)):0
  const details=[
    p.total&&p.phase!=='ready'?`${size(p.done)} из ${size(p.total)}`:'',
    files&&p.bytes_per_sec?size(p.bytes_per_sec)+'/с':'',
    files&&p.eta_secs?'≈ '+duration(p.eta_secs):''
  ].filter(Boolean).join(' · ')
  const phase=esc(phases[p.phase]||'Подготовка')
  return `<div class="row between"><b>${phase}</b><span>${esc(details)}</span><b>${p.total?percent+'%':''}</b></div>
    <div role="progressbar" aria-label="${phase}" ${p.total?`aria-valuenow="${percent}"`:''} class="meter ${p.total?'':'unknown'}"><i style="width:${percent}%"></i></div>`
}
export function transfer(data:Overview){
  const node=$('#transfer')
  const p=data.progress
  node.hidden=!p
  html(node,p?meter(p):'')
  $('#rail').classList.toggle('transferring',!!data.operation?.progress||!!p)
  if(modal().open&&modal().className==='downloads')downloads(data)
}
export function downloads(data:Overview){
  if(!modal().open||modal().className!=='downloads'){
    show('Загрузки','<div id="download-details"></div>','downloads','GrailWar')
  }
  const op=data.operation
  const p=op?.progress||data.progress
  const previous=data.outcome
  const card=data.projects.find(c=>c.project_id===(op?.project_id||data.project_id))
  const name=card?`${card.name} · ${card.game_name}`:'Проект недоступен'
  const cancel=op?.can_cancel&&(p||!card||card.state!=='active')?action(p?'cancel-download':'end-remote',p?'Отменить':'Завершить сессию',undefined,'lite',`data-operation="${esc(op.operation_id)}" data-owner="${esc(op.project_id)}"`):''
  const open=card&&card.project_id!==data.project_id?action('project-'+card.project_id,'К проекту','right','link'):''
  const content=p?`<p>${esc(p.phase==='launcher'?'GrailWar Launcher':name)}</p>${meter(p)}`
    :op?`<p>${esc(name)}</p><b>Игровая сессия</b>`
    :previous?.progress?.phase==='download'?`<p>${esc(name)}</p>${meter(previous.progress)}<p>${esc(reasonText(previous.code))}</p>`
    :`<div class="empty-downloads">${icon('download',30)}<b>Нет активных загрузок</b></div>`
  html($('#download-details'),content+(cancel||open?`<div class="row end">${open}${cancel}</div>`:''))
}
