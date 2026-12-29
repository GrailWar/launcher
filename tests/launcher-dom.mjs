// Launcher's production bundle in an isolated JS DOM, with the Tauri command boundary mocked.
import {JSDOM, VirtualConsole} from 'jsdom'
import {readFileSync} from 'node:fs'
import {strict as assert} from 'node:assert'
import {setImmediate as tick} from 'node:timers/promises'

const root=new URL('../dist/',import.meta.url)
const html=readFileSync(new URL('index.html',root),'utf8')
const user={name:'Игрок',steam:'local',staff:false,scope:'launcher'}
const seat={kind:'participant',title:'Тест <a> & GrailWar',event:7}
const project=(id,name,fields={})=>({project_id:id,name,game_name:'Garry’s Mod',game_id:'gmod',adapter_id:'gmod',
  state:'active',cover:'',revision:1,capabilities:['assignment','sessions'],...fields})
const library=()=>[project('grailwar','GrailWar',{cover:'grailwar',capabilities:['legacy','workshop','preload']}),
  project('enua','Enua',{cover:'enua',game_name:'Minecraft Java Edition',game_id:'minecraft-java',adapter_id:'minecraft-java',state:'preview',capabilities:[]})]
const server=id=>({id,name:'Сервер '+id,state:'LOBBY',players:1,capacity:128,age:10,release:'production:4'})
const moduleRow=(id,fields={})=>({id,name:id,description:'Test',size:100,compatible:true,enabled:false,
  required:false,dependencies:[],conflicts:[],status:null,...fields})
async function fixture(identity,play=null,consent=true,auto_update=false){
  const messages=[]
  const vc=new VirtualConsole()
  vc.on('jsdomError',e=>messages.push(e.message))
  const dom=new JSDOM(html,{url:'https://launcher.test/',runScripts:'outside-only',pretendToBeVisual:true,virtualConsole:vc})
  const w=dom.window,d=w.document
  const calls=[],events={},callbacks=[]
  const catalog=[moduleRow('base',{required:true,enabled:true}),moduleRow('extra',{dependencies:['base']})]
  const errors={}
  const waits=new Map()
  function defer(cmd){
    let release
    waits.set(cmd,new Promise(resolve=>{release=resolve}))
    return async()=>{waits.delete(cmd);release();await tick()}
  }
  const first=server('A'),second={...server('B'),play}
  const model={project_id:'grailwar',projects:library(),operation:null,recovery:'idle',settings:{server:'A',auto_update,minimize:true,consent,display:'default',graphics:{modules:{}},limits:{connections:3,kib_per_sec:0},cache_mib:32,discord:true,interval_secs:0},
    config:{servers:[first,second],news:[],discord:{interval_secs:45},maintenance:false,updater:false},
    problem:null,discord:'unconfigured',activity:'launcher',label:'В лаунчере',progress:null,busy:false,version:'0.2.0'}
  const prefs=new Map([['grailwar',model.settings]])
  const health={game:true,installed:true,updater:false}
  const chooser={selected:false}
  const account={providers:['steam'],result:null,current:identity}
  const approvals=[]
  const timeout=w.setTimeout.bind(w)
  w.setTimeout=(fn,ms,...args)=>ms===2400?approvals.push(fn):timeout(fn,ms,...args)
  w.HTMLDialogElement.prototype.showModal=function(){this.open=true}
  w.HTMLDialogElement.prototype.close=function(){this.open=false;this.dispatchEvent(new w.Event('close'))}
  w.fetch=()=>{throw Error('Network access was not expected')}
  w.__TAURI_INTERNALS__={
    transformCallback(fn){return callbacks.push(fn)-1},
    invoke:async(cmd,args={})=>{
      calls.push({cmd,args})
      if(waits.has(cmd))await waits.get(cmd)
      if(errors[cmd])throw Error(errors[cmd])
      switch(cmd){
        case 'plugin:event|listen':events[args.event]=callbacks[args.handler];return 1
        case 'profile':return account.current
        case 'login_providers':return account.providers
        case 'login':{
          const id=calls.filter(c=>c.cmd==='login').length.toString(16).repeat(32)
          return {id,code:id.slice(0,8),expires:Math.floor(Date.now()/1000)+300}
        }
        case 'open_login':return
        case 'exchange':
          assert.deepEqual(Object.keys(args),['id'])
          return !!account.result
        case 'finish_login':
          assert.deepEqual(Object.keys(args),['id'])
          if(account.result)account.current=account.result
          return account.result
        case 'cancel_login':return
        case 'overview':{
          const value=structuredClone(model)
          if(value.operation&&value.operation.project_id!==value.project_id){
            Object.assign(value,{busy:false,blocked:true,progress:null,activity:'launcher',mapStage:null,menu:false,connect:false})
          }
          return value
        }
        case 'select_project':
          assert(model.projects.some(p=>p.project_id===args.projectId))
          prefs.set(model.project_id,model.settings)
          model.project_id=args.projectId
          model.settings=prefs.get(args.projectId)||{...model.settings,graphics:{modules:{}},auto_update:false}
          return
        case 'cancel':case 'enter_map':return
        case 'modules':return {revision:'c'.repeat(64),rows:catalog.map(m=>({...m,enabled:m.required||(model.settings.graphics.modules[m.id]??m.enabled)}))}
        case 'choose_steam':return args.reset||chooser.selected
        case 'diagnostics':return args.extended?{
          game:{build:'12345',branch:'public'},installed:[4,'production'],release_keys:1,package_keys:2,updater:false,
          timings:[['Загрузка',10]],joins:{normal:1000,menu:800,map:300,preparation:1200},
          vulkan:[{name:'Video <device>',api:'1.4',driver:'123',supported:true,missing:[]}]
        }:structuredClone(health)
        case 'report':return
        case 'save':model.settings=args.settings;return
        case 'perform':return ''
        case 'refresh':case 'page':return
        case 'logout':account.current=null;first.play=second.play=null;return
        default:throw Error('Unexpected command '+cmd)
      }
    },
  }
  const code=readFileSync(new URL(d.querySelector('script[type=module]').getAttribute('src').slice(1),root),'utf8')
  w.eval(code)
  const click=async(action)=>{
    const el=d.querySelector('[data-action="'+action+'"]')
    assert(el&&!el.disabled,'control unavailable '+action)
    el.click()
    await tick()
  }
  const update=async()=>{events.change({event:'change'});await tick()}
  const button=()=>d.querySelector('#play')
  const runs=()=>calls.filter(x=>x.cmd==='perform').map(x=>x.args)
  await tick()
  const finish=()=>{w.close();assert.deepEqual(messages,[])}
  const modules=async()=>{
    await click('settings')
    d.querySelector('[data-tab="modules"]').click()
    await tick()
    return id=>d.querySelector(`[data-module="${id}"]`)
  }
  const progress=async payload=>{events.progress({payload});await tick()}
  const approve=async p=>{account.result=p;assert(approvals.length);approvals.shift()();await tick()}
  return {d,click,calls,update,model,button,runs,first,second,finish,modules,catalog,errors,progress,health,chooser,account,approve,defer}
}
{
  const f=await fixture(null,seat,true,true)
  await f.click('account')
  assert(!f.d.querySelector('[data-action="login-microsoft"]'),'No Microsoft login until the server advertises it')
  await f.click('back')
  f.account.providers.push('microsoft')
  await f.click('account')
  assert(f.d.querySelector('[data-action="login-microsoft"]'),'Microsoft missing from configured GrailWar login')
  await f.click('login-microsoft')
  assert.equal(f.calls.find(x=>x.cmd==='login').args.provider,'microsoft')
  assert.equal(f.d.querySelector('.code').textContent,'11111111')
  const msa={provider:'microsoft',providers:['microsoft'],scope:'launcher',steam:'',name:'',staff:false,links_enabled:true,account_id:'a'.repeat(32)}
  await f.approve(msa)
  assert.match(f.d.querySelector('#account').textContent,/Microsoft/)
  assert(f.button().disabled)
  assert.equal(f.runs().length,0,'Microsoft login initiated a GMod operation')
  assert.match(f.d.querySelector('#play-state').textContent,/Steam/)
  await f.click('account')
  assert(!f.d.querySelector('dialog').textContent.includes('Steam ID'))
  assert(!f.d.querySelector('[data-action="unlink-microsoft"]'))
  await f.click('link-steam')
  assert.equal(f.calls.filter(x=>x.cmd==='login').at(-1).args.action,'link')
  await f.approve({...msa,providers:['microsoft','steam']})
  await f.click('account')
  assert(!f.d.querySelector('[data-action="link-steam"]'))
  await f.click('unlink-steam')
  assert(!f.calls.some(c=>c.args.action==='unlink'))
  await f.click('confirm-unlink-steam')
  assert.equal(f.calls.filter(x=>x.cmd==='login').at(-1).args.action,'unlink')
  f.d.querySelector('dialog').close()
  await f.approve(msa)
  assert.equal(f.calls.filter(c=>c.cmd==='exchange').length,2,'Cancelled request still polled')
  assert(f.calls.some(c=>c.cmd==='cancel_login'))
  assert(f.button().disabled)
  f.finish()
}
{
  const f=await fixture({...user,provider:'steam',providers:['steam'],links_enabled:true})
  await f.click('account')
  assert(f.d.querySelector('[data-action="link-microsoft"]'))
  assert(!f.d.querySelector('[data-action="unlink-steam"]'))
  assert.equal(f.calls.filter(c=>c.cmd==='login_providers').length,0)
  f.finish()
}
{
  const steam={...user,provider:'steam',providers:['steam'],links_enabled:true,account_id:'a'.repeat(32)}
  const f=await fixture(steam)
  await f.click('account')
  await f.click('link-microsoft')
  const release=f.defer('exchange')
  // The Web Core has already applied the two browser proofs, while this
  // client has yet to receive the updated profile.
  const linked={...steam,providers:['microsoft','steam']}
  await f.approve(linked)
  await f.click('back')
  f.account.current=linked
  await release()
  await f.click('account')
  assert(f.d.querySelector('[data-action="unlink-microsoft"]'),'A committed browser link remained stale after reopening the profile')
  assert(!f.calls.some(c=>c.cmd==='finish_login'||c.cmd==='refresh'))
  await f.click('unlink-microsoft')
  assert(f.d.querySelector('[data-action="confirm-unlink-microsoft"]'))
  await f.click('back')
  const profile=f.defer('profile')
  await f.click('account')
  assert(!f.d.querySelector('[data-action="unlink-microsoft"]:not(:disabled)'),'Enabled a stale link action before verification')
  assert(!f.d.querySelector('[data-action="logout"]').disabled)
  await f.click('back')
  await f.click('settings')
  f.account.current={...linked,name:'Чужой профиль',account_id:'b'.repeat(32)}
  await profile()
  assert(f.d.querySelector('#preferences')&&!f.d.querySelector('#dialog-status'))
  assert.equal(f.d.querySelector('#account b').textContent,user.name)
  await f.click('back')
  await f.click('account')
  assert(!f.d.body.textContent.includes('Чужой профиль'))
  assert(!f.d.querySelector('.identity-link [data-action]:not(:disabled)'))
  await f.click('back')
  f.errors.profile='Не удалось связаться с grailwar.ru. internal-test-value'
  await f.click('account')
  assert(!f.d.querySelector('.identity-link [data-action]:not(:disabled)'))
  assert(!f.d.body.textContent.includes('internal-test-value'))
  await f.click('logout')
  assert.equal(f.d.querySelector('#account').textContent.trim(),'Профиль')
  f.finish()
}
{
  const f=await fixture(null,seat,true,true)
  await f.click('login')
  const release=f.defer('exchange')
  await f.approve(user)
  await f.click('back')
  await f.click('settings')
  await release()
  await f.update()
  assert.equal(f.d.querySelector('#account').textContent.trim(),'Профиль','Cancelled login changed the active profile')
  assert(!f.calls.some(c=>c.cmd==='finish_login'||c.cmd==='refresh')&&!f.runs().length,'Cancelled login resumed game preparation')
  assert(f.d.querySelector('dialog').open&&f.d.querySelector('#preferences'))
  f.finish()
}
{
  const f=await fixture(null)
  const release=f.defer('login')
  await f.click('login')
  await f.click('back')
  await release()
  assert(!f.calls.some(c=>c.cmd==='open_login'),'A cancelled login opened the system browser')
  assert(f.calls.some(c=>c.cmd==='cancel_login'))
  await f.click('login')
  await f.approve(user)
  assert.equal(f.calls.filter(c=>c.cmd==='open_login').length,1)
  assert.equal(f.calls.filter(c=>c.cmd==='finish_login').length,1)
  assert.equal(f.calls.find(c=>c.cmd==='finish_login').args.id,'2'.repeat(32))
  assert.equal(f.d.querySelector('#account b').textContent,user.name)
  f.finish()
}
{
  const f=await fixture(null)
  const dialog=f.d.querySelector('dialog')
  // Browsers queue 'close' as a separate task, even if another flow reuses the dialog.
  dialog.close=function(){this.open=false}
  await f.click('login')
  const release=f.defer('exchange')
  await f.approve(user)
  await f.click('back')
  await f.click('login')
  dialog.dispatchEvent(new dialog.ownerDocument.defaultView.Event('close'))
  await release()
  assert.deepEqual(f.calls.filter(c=>c.cmd==='cancel_login').map(c=>c.args.id),['1'.repeat(32)])
  assert.equal(f.d.querySelector('.code').textContent,'22222222')
  assert(!f.calls.some(c=>c.cmd==='finish_login'))
  const finish=f.defer('finish_login')
  await f.approve({...user,name:'Второй'})
  assert(!dialog.open||!dialog.querySelector('[data-action="back"]:not(:disabled)'),'Cancel offered after final confirmation')
  const w=dialog.ownerDocument.defaultView
  assert(!dialog.dispatchEvent(new w.Event('cancel',{cancelable:true})))
  dialog.dispatchEvent(new w.MouseEvent('click',{clientX:999,clientY:999,bubbles:true}))
  assert(dialog.open,'Backdrop dismissed the account commit')
  await finish()
  assert(dialog.dispatchEvent(new w.Event('cancel',{cancelable:true})))
  assert.equal(f.d.querySelector('#account b').textContent,'Второй')
  assert.deepEqual(f.calls.filter(c=>c.cmd==='finish_login').map(c=>c.args.id),['2'.repeat(32)])
  f.finish()
}
{
  const f=await fixture(null)
  await f.click('login')
  f.errors.finish_login='Срок подтверждения истёк. internal-test-value'
  await f.approve(user)
  assert(!f.d.querySelector('dialog').open)
  assert.equal(f.calls.filter(c=>c.cmd==='cancel_login').length,1)
  assert.equal(f.d.querySelector('#account').textContent.trim(),'Профиль')
  assert.match(f.d.querySelector('#toast').textContent,/ещё раз/)
  assert(!f.d.body.textContent.includes('internal-test-value'))
  delete f.errors.finish_login
  await f.click('login')
  await f.approve(user)
  assert.equal(f.d.querySelector('#account b').textContent,user.name)
  f.finish()
}
{
  const f=await fixture(user)
  const field=await f.modules()
  f.d.querySelector('[data-tab="general"]').click()
  const checks=()=>f.calls.filter(c=>c.cmd==='diagnostics').length
  const previous=checks()
  await f.click('choose')
  assert(!f.d.querySelector('#dialog-status'),'Cancelled Steam folder selection reported success')
  assert.equal(checks(),previous,'Cancelled folder selection started a scan')
  assert(field('extra'))
  const release=f.defer('choose_steam')
  f.chooser.selected=true
  await f.click('choose')
  for(const action of ['choose','reset-steam','save']){
    assert(f.d.querySelector(`[data-action="${action}"]`).disabled,`Concurrent ${action} during folder selection`)
  }
  await release()
  const last=f.calls.filter(c=>c.cmd==='choose_steam').at(-1)
  assert.equal(last.args.projectId,'grailwar')
  assert.equal(last.args.reset,false)
  assert.equal(checks(),previous+1)
  assert.match(f.d.querySelector('#dialog-status').textContent,/проверен/)
  assert(!field('extra'),'Previously checked modules survived a change of Steam installation')
  f.d.querySelector('[data-tab="modules"]').click()
  await tick()
  assert(field('extra'))
  assert.equal(f.calls.filter(c=>c.cmd==='modules').length,2)
  field('extra').click()
  f.d.querySelector('[data-tab="general"]').click()
  await f.click('reset-steam')
  assert(field('extra').checked)
  assert.equal(f.calls.filter(c=>c.cmd==='choose_steam').length,2,'Unsaved module choices lost')
  assert.match(f.d.querySelector('#form-error').textContent,/модул/)
  field('extra').click()
  f.health.game=false
  await f.click('reset-steam')
  assert.equal(f.calls.filter(c=>c.cmd==='choose_steam').at(-1).args.reset,true)
  assert(!f.d.querySelector('#dialog-status.good'),'Unresolved automatic Steam path reported success')
  assert.match(f.d.querySelector('#dialog-status').textContent,/Steam/)
  f.finish()
}
for(const rejected of [false,true]){
  const f=await fixture(user)
  await f.click('settings')
  f.chooser.selected=true
  const release=f.defer('choose_steam')
  await f.click('choose')
  await f.click('back')
  await f.click('account')
  if(rejected)f.errors.choose_steam='Не найден Steam.'
  await release()
  assert(!f.d.querySelector('#dialog-status'),'Late folder selection wrote into another window')
  assert(f.d.querySelector('dialog').open&&f.d.querySelector('.profile-line'))
  f.finish()
}
{
  const f=await fixture(null)
  assert(f.d.querySelector('#actions [data-action="login"]'),'The guest can sign in directly')
  assert(f.button().hidden&&f.button().disabled)
  await f.click('library')
  assert(f.d.querySelector('dialog').open)
  assert.match(f.d.querySelector('dialog').textContent,/Garry’s Mod/)
  assert.match(f.d.querySelector('dialog').textContent,/Minecraft/)
  assert.deepEqual([...f.d.querySelectorAll('.project-card b')].map(e=>e.textContent),['GrailWar','Enua'])
  await f.click('project-enua')
  assert.equal(f.d.querySelector('#next-title').getAttribute('aria-label'),'Enua')
  assert.match(f.d.querySelector('#preview .game-label').textContent,/Minecraft Java Edition/)
  assert(f.d.querySelector('#hero').hidden)
  assert(!f.d.querySelector('#preview').hidden)
  assert.match(f.d.querySelector('#preview').textContent,/В разработке/)
  await f.update()
  assert(f.d.querySelector('#hero').hidden)
  assert.equal(f.runs().length,0)
  await f.click('project-grailwar')
  assert(!f.d.querySelector('#hero').hidden)
  assert(f.d.querySelector('#preview').hidden)
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.model.busy=true
  const job={operation_id:'a'.repeat(64),project_id:'grailwar',sequence:1,kind:'install',can_cancel:true}
  const first={...job,phase:'download',done:4,total:10,bytes_per_sec:2,remaining:6,eta_secs:3}
  f.model.progress=first
  f.model.operation={...job,progress:first}
  await f.update()
  await f.click('project-enua')
  assert(f.d.querySelector('#hero').hidden,'Navigation stays available while a project downloads')
  assert(!f.d.querySelector('#preview').hidden)
  assert(f.d.querySelector('#transfer').hidden)
  await f.click('downloads')
  assert.match(f.d.querySelector('dialog').textContent,/40%/)
  await f.progress({...first,operation_id:'b'.repeat(64),sequence:2,done:7})
  assert.match(f.d.querySelector('dialog').textContent,/40%/)
  await f.progress({...first,sequence:2,done:6})
  assert.match(f.d.querySelector('dialog').textContent,/60%/)
  const cancel=f.d.querySelector('[data-action="cancel-download"]')
  cancel.focus()
  await f.progress({...first,sequence:3,done:7})
  assert.equal(f.d.activeElement.dataset.action,'cancel-download','Progress must preserve keyboard focus')
  await f.progress(first)
  assert.match(f.d.querySelector('dialog').textContent,/70%/)
  const count=()=>f.calls.filter(c=>c.cmd==='overview').length
  const before=count()
  f.model.operation={...job,sequence:5,progress:{...first,sequence:5,done:8}}
  await f.progress({...first,sequence:5,done:10})
  assert(count()>before,'A gap must refresh the authoritative snapshot')
  assert.match(f.d.querySelector('dialog').textContent,/80%/)
  await f.click('cancel-download')
  assert.deepEqual({...f.calls.find(c=>c.cmd==='cancel').args},{projectId:'grailwar',operationId:job.operation_id})
  f.model.progress=null
  f.model.operation=null
  f.model.busy=false
  await f.update()
  await f.progress({...first,sequence:5,done:10})
  assert.match(f.d.querySelector('dialog').textContent,/Нет активных загрузок/)
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.model.projects.push(project('amber','Хрустальный город'))
  await f.update()
  await f.click('project-amber')
  f.model.outcome={project_id:'amber',operation_id:'failed',code:'install',progress:null}
  await f.update()
  assert.match(f.button().textContent,/Восстановить/)
  assert.match(f.d.querySelector('#play-state').textContent,/проверку/)
  await f.click('repair')
  await f.click('run/repair')
  assert.equal(f.runs()[0].projectId,'amber')
  await f.click('diagnostics')
  await f.click('remove')
  assert.match(f.d.querySelector('#modal').textContent,/Хрустальный город/)
  assert.equal(f.runs().length,1)
  await f.click('run/remove')
  assert.deepEqual(f.runs().map(x=>[x.projectId,x.operation]),[['amber','repair'],['amber','remove']])
  f.finish()
}
{
  const f=await fixture(user,seat)
  const op={operation_id:'a'.repeat(64),project_id:'grailwar',kind:'play',sequence:13,progress:null,can_cancel:true}
  Object.assign(f.model,{operation:op,busy:true,activity:{playing:{started:1}},label:'На сервере GrailWar'})
  f.model.projects.push(project('amber','Второй проект'))
  await f.update()
  await f.click('project-amber')
  assert(f.button().disabled)
  assert.doesNotMatch(f.button().textContent,/Завершить/)
  await f.click('account')
  assert(f.d.querySelector('[data-action="logout"]').disabled)
  await f.click('back')
  await f.click('downloads')
  assert.match(f.d.querySelector('#download-details').textContent,/Игровая сессия/)
  await f.click('project-grailwar')
  await f.click('cancel')
  f.model.operation={...op,operation_id:'b'.repeat(64)}
  await f.update()
  await f.click('end')
  assert(!f.calls.some(c=>c.cmd==='cancel'),'Stale confirmation cannot cancel a different operation')
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.model.projects.push(project('amber','Хрустальный город <img onerror="x"> & Лето'))
  await f.update()
  await f.click('project-amber')
  assert.equal(f.d.querySelector('#launcher').dataset.project,'amber')
  assert.match(f.d.querySelector('#project-title').textContent,/Хрустальный город <img/)
  assert(!f.d.querySelector('#project-title img'))
  assert(!f.d.querySelector('#play-state [data-action="prelaunch"]'))
  await f.click('play')
  assert.equal(f.runs()[0].projectId,'amber')
  const field=await f.modules()
  field('extra').click();await f.click('save')
  assert.equal(f.calls.find(c=>c.cmd==='save').args.projectId,'amber')
  assert.equal(f.calls.find(c=>c.cmd==='modules').args.projectId,'amber')
  await f.click('project-grailwar')
  assert(!(await f.modules())('extra').checked)
  await f.click('back')
  f.model.projects.pop();await f.update()
  assert(!f.d.querySelector('[data-action="project-amber"]'),'Revoked private card must disappear')
  f.model.projects.push(project('future','Новая игра',{adapter_id:'future'}),project('work','Тест',{state:'maintenance'}))
  await f.update()
  await f.click('project-future')
  assert.match(f.d.querySelector('#preview').textContent,/Обновите лаунчер/)
  await f.click('project-work')
  assert.match(f.d.querySelector('#preview').textContent,/Технические работы/)
  await f.click('project-grailwar')
  f.model.projects=[];f.model.project_id=''
  await f.update()
  assert(!f.d.querySelector('.project-icon'))
  assert.match(f.d.querySelector('#preview').textContent,/Нет доступных проектов/)
  f.finish()
}
{
  const f=await fixture(user,seat)
  Object.assign(f.health,{game:false,installed:false,problem:'Steam',code:'steam'})
  await f.click('home')
  assert(f.button().disabled)
  assert.match(f.d.querySelector('#play-state').textContent,/Steam/)
  Object.assign(f.health,{game:true,problem:null,code:null})
  await f.click('home')
  assert.match(f.button().textContent,/Установить/)
  f.health.resumable=true
  await f.click('home')
  assert.match(f.button().textContent,/Продолжить/)
  Object.assign(f.health,{resumable:false,installed:true,release:'production:1'})
  await f.click('home')
  assert.match(f.button().textContent,/Обновить/)
  f.model.problem='Нет сети'
  await f.update()
  assert(f.button().disabled)
  assert.equal(f.runs().length,0)
  f.finish()
}
for(const [u,grant] of [[null,null],[null,seat],[user,null],[user,{kind:'participant',event:0}],[user,{kind:'wrong',event:0}]]){
  const f=await fixture(u,grant)
  assert(!f.d.querySelector('[data-action="prelaunch"]'))
  assert(f.button().disabled)
  f.button().click();await tick()
  assert.equal(f.runs().length,0)
  assert(f.d.querySelector(u?'[data-action="page/games"]':'[data-action="login"]'))
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.second.release=null
  f.model.settings.auto_update=true
  await f.update()
  assert(f.button().disabled)
  assert.match(f.d.querySelector('#play-state').textContent,/ресурсы пока недоступны/)
  assert.doesNotMatch(f.d.querySelector('#client').textContent,/Игра готова/)
  assert(!f.d.querySelector('[data-action="prelaunch"]'))
  await f.modules()
  assert.match(f.d.querySelector('#module-list').textContent,/ресурсы пока недоступны/)
  assert(!f.calls.some(c=>c.cmd==='modules'))
  await f.click('back')
  await f.click('reload')
  assert.equal(f.runs().length,0)
  f.second.release='production:1'
  await f.update()
  assert(!f.button().disabled)
  assert.deepEqual(f.runs().map(x=>x.operation),['auto'])
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.model.recovery='restoring';await f.update()
  assert(f.button().disabled)
  f.model.recovery='failed';await f.update()
  assert(f.button().disabled)
  assert.match(f.d.querySelector('#play-state').textContent,/Не удалось вернуть файлы Steam/)
  await f.click('restore')
  await f.click('run/restore')
  assert.equal(f.runs()[0].operation,'restore')
  f.model.recovery='idle';await f.update()
  assert(!f.button().disabled)
  f.finish()
}
for(const grant of [seat,{kind:'gm',event:0},{kind:'admin',event:0}]){
  const f=await fixture(user,grant)
  assert.equal(f.button().disabled,false)
  assert.doesNotMatch(f.d.querySelector('#server').textContent,/Сервер B|test.invalid/)
  if(grant===seat){
    assert(f.d.querySelector('#server').textContent.includes(seat.title))
    assert(!f.d.querySelector('#server a'))
  }
  assert(!f.d.querySelector('[data-action="servers"]'))
  await f.click('play')
  assert.equal(f.runs().length,1)
  assert.equal(f.runs()[0].operation,'play')
  assert.equal(f.runs()[0].target.server,'B')
  assert.equal(f.runs()[0].target.event,grant.event)
  assert(!f.d.querySelector('#modal').open)
  f.model.problem='Сбой связи';await f.update();assert(f.button().disabled)
  f.model.problem=null;f.model.config.maintenance=true;await f.update();assert(f.button().disabled)
  f.model.config.maintenance=false;f.second.age=60;await f.update();assert(f.button().disabled)
  f.second.age=5;f.second.play=null;await f.update();assert(f.button().disabled)
  f.second.play=grant;await f.update();assert(!f.button().disabled)
  await f.click('account');await f.click('logout');assert(f.button().disabled)
  f.finish()
}
{
  const f=await fixture(user,{kind:'admin',event:0})
  f.first.play={kind:'admin',event:0}
  f.first.session_title='sleeping'
  f.second.session_title='Вечерняя игра'
  await f.update()
  await f.click('servers')
  const box=f.d.querySelector('#modal')
  assert.match(box.textContent,/Резервная сессия/)
  assert.doesNotMatch(box.textContent,/sleeping/)
  assert.match(box.textContent,/Вечерняя игра/)
  assert.doesNotMatch(box.textContent,/Сервер [AB]|test.invalid/)
  f.first.play=null
  await f.update()
  assert(!box.open)
  assert(!f.d.querySelector('[data-action="servers"]'))
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.first.play={...seat,event:8}
  await f.update()
  await f.click('servers')
  const release=f.defer('save')
  f.d.querySelector('[data-server="B"]').click()
  await tick()
  if(f.d.querySelector('dialog').open)await f.click('back')
  await f.click('settings')
  await release()
  assert(f.d.querySelector('dialog').open&&f.d.querySelector('#preferences'),'Late server selection dismissed the settings')
  assert.equal(f.model.settings.server,'B')
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.first.play={...seat,event:8}
  await f.update()
  await f.click('servers')
  const release=f.defer('save')
  f.d.querySelector('[data-server="B"]').click()
  await f.update()
  assert([...f.d.querySelectorAll('[data-server]')].every(row=>row.disabled))
  await release()
  assert(!f.d.querySelector('dialog').open)
  await f.click('play')
  assert.equal(f.runs()[0].target.server,'B')
  f.finish()
}
{
  const f=await fixture(user,seat)
  await f.click('prelaunch')
  assert.match(f.d.querySelector('#modal').textContent,/Workshop/)
  assert.equal(f.runs().length,0)
  await f.click('run/prelaunch')
  assert.deepEqual(f.runs().map(v=>v.operation),['prelaunch'])
  assert.equal(f.runs()[0].target,null)
  f.model.menu=true
  await f.update()
  assert.match(f.button().textContent,/Войти/)
  assert(!f.d.querySelector('[data-action="prelaunch"]'))
  f.second.play=null
  await f.update()
  assert(f.button().disabled)
  f.second.play=seat
  await f.update()
  await f.click('play')
  assert.equal(f.runs()[1].target.event,seat.event)
  f.model.busy=true;f.model.activity='connecting';f.model.connect=true
  await f.update()
  await f.click('join-help')
  assert.doesNotMatch(f.d.querySelector('#modal').textContent,/127[.]0[.]0[.]1|connect /)
  f.finish()
}
const stale=await fixture(user,seat,false)
await stale.click('play')
assert(stale.d.querySelector('[data-action="accept"]'))
stale.second.play={...seat,event:8};await stale.update()
await stale.click('accept')
assert.equal(stale.runs().length,0)
stale.finish()
{
  const f=await fixture(user,seat,false)
  await f.click('play')
  const release=f.defer('save')
  await f.click('accept')
  await f.click('back')
  await f.click('settings')
  await release()
  assert(!f.runs().length,'Late consent started a cancelled game')
  assert(f.d.querySelector('dialog').open&&f.d.querySelector('#preferences'),'Late consent dismissed another window')
  f.finish()
}
for(const prelaunch of [false,true]){
  const f=await fixture(user,seat,false,true)
  f.model.settings.prelaunch=prelaunch
  await f.update()
  await f.click('play')
  const release=f.defer('save')
  await f.click('accept')
  await f.click('back')
  await release()
  await f.update()
  assert(!f.runs().length,'Automatic update resumed a cancelled action')
  f.second.release='production:5'
  await f.update()
  assert.deepEqual(f.runs().map(x=>x.operation),['auto'])
  f.finish()
}
{
  const f=await fixture(user,seat,false,true)
  await f.click('play')
  await f.click('accept')
  await f.update()
  assert.deepEqual(f.runs().map(x=>x.operation),['play'],'Consent must start the selected game exactly once')
  f.finish()
}
const auto=await fixture(user,seat,true,true)
await auto.update();await auto.update()
assert.equal(auto.runs().length,1)
auto.second.release='production:5';await auto.update()
assert.equal(auto.runs().length,2)
assert(auto.runs().every(x=>x.operation==='auto'))
auto.finish()

{
  const f=await fixture(user,seat)
  const dialog=f.d.querySelector('dialog')
  const release=f.defer('modules')
  const field=await f.modules()
  assert(!field('extra'))
  f.second.release='production:5'
  await f.update()
  await release()
  assert(!dialog.open&&!field('extra'),'Old module list survived a new generation')
  const refreshed=await f.modules()
  refreshed('extra').click()
  f.second.players=2
  await f.update()
  assert(dialog.open&&refreshed('extra').checked,'Online refresh discarded unsaved choices')
  f.first.play=seat
  await f.update()
  assert(!dialog.open&&!refreshed('extra'),'Module choices were reused on another server')
  await f.modules()
  f.model.projects[0].revision++
  await f.update()
  assert(!dialog.open&&!refreshed('extra'),'Project revision did not invalidate open settings')
  assert(!f.calls.some(c=>c.cmd==='save')&&!f.runs().length)
  f.finish()
}
{
  const f=await fixture(user,seat)
  const release=f.defer('modules')
  const field=await f.modules()
  await f.click('back')
  await release()
  assert(!field('extra'),'A closed window received private module details')
  f.finish()
}
{
  const f=await fixture(user,seat)
  const field=await f.modules()
  field('extra').click()
  const release=f.defer('save')
  await f.click('save')
  await f.click('back')
  await release()
  assert(!f.runs().length,'Late save started an installation after closing settings')
  f.finish()
}
{
  const f=await fixture(user,seat)
  const field=await f.modules()
  field('extra').click()
  f.d.querySelector('[name="auto_update"]').checked=true
  f.d.querySelector('[name="prelaunch"]').checked=true
  const release=f.defer('save')
  await f.click('save')
  await f.click('back')
  await release()
  await f.update()
  assert(!f.runs().length,'A dismissed module change scheduled an automatic prelaunch')
  f.finish()
}
{
  const f=await fixture({...user,staff:true},seat)
  const release=f.defer('diagnostics')
  await f.click('diagnostics')
  await f.click('back')
  f.errors.diagnostics='Недостаточно прав.'
  await release()
  assert(f.d.querySelector('#toast').hidden,'A dismissed diagnostic reported a stale error')
  f.finish()
}
{
  const f=await fixture({...user,staff:true},seat)
  const release=f.defer('diagnostics')
  await f.click('diagnostics')
  f.model.projects[0].revision++
  await f.update()
  await release()
  assert(!f.d.querySelector('dialog').open,'A previous project revision retained the diagnostic')
  assert(!f.d.body.textContent.includes('Video <device>'))
  f.finish()
}

{
  const f=await fixture(user,seat)
  await f.click('diagnostics')
  assert(!f.calls.some(x=>x.cmd==='diagnostics'&&x.args.extended))
  assert(!f.d.querySelector('dialog').textContent.includes('Диагностика'))
  await f.click('back')
  const field=await f.modules()
  const base=field('base')
  assert(base.checked&&base.disabled)
  const extra=field('extra')
  assert(!extra.checked&&!extra.disabled)
  extra.click()
  await f.click('save')
  assert.equal(f.calls.find(c=>c.cmd==='save').args.moduleRevision,'c'.repeat(64))
  assert.equal(f.model.settings.graphics.modules.extra,true)
  assert(f.runs().some(x=>x.operation==='install'))
  f.second.release='production:5'
  f.catalog[1].status='Доступно обновление'
  await f.update()
  const refreshed=await f.modules()
  assert(refreshed('extra').checked)
  assert.match(f.d.querySelector('#module-list').textContent,/Доступно обновление/)
  refreshed('extra').click()
  await f.click('save')
  assert.equal(f.model.settings.graphics.modules.extra,false)
  assert.deepEqual(f.runs().map(x=>x.operation),['install','install'])
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.catalog.push(moduleRow('default',{enabled:true,description:'A <script> & B'}))
  f.model.settings.graphics.modules.removed=false
  await f.update()
  const field=await f.modules()
  assert(!f.d.querySelector('#module-list script'))
  assert(field('default').checked)
  field('extra').click();field('extra').click()
  await f.click('save')
  assert.deepEqual({...f.model.settings.graphics.modules},{removed:false})
  assert.equal(f.runs().length,0)
  f.catalog[2].enabled=false
  const updated=await f.modules()
  assert(!updated('default').checked,'unchanged defaults should follow the new release')
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.catalog.push(moduleRow('textures',{name:'Текстуры',dependencies:['extra'],conflicts:['other']}),
    moduleRow('other',{name:'Другие текстуры'}),moduleRow('unsupported',{compatible:false,reason:'Обновите драйвер.'}))
  const field=await f.modules()
  assert(field('unsupported').disabled)
  field('textures').click()
  const problem=()=>f.d.querySelector('#module-issue').textContent
  assert.match(problem(),/включите: extra/)
  assert(!f.d.querySelector('.panes #module-issue'))
  f.d.querySelector('[data-tab="general"]').click()
  assert(f.d.querySelector('#module-issue').hidden)
  await f.click('save')
  assert(!f.d.querySelector('#module-issue').hidden)
  assert(!f.calls.some(c=>c.cmd==='save'))
  field('extra').click()
  assert.equal(problem(),'')
  field('other').click()
  assert.match(problem(),/несовместим.*Другие текстуры/)
  await f.click('save')
  assert(!f.calls.some(c=>c.cmd==='save'))
  field('other').click()
  f.errors.save='Состав модулей изменился. internal-test-value'
  await f.click('save')
  assert.match(f.d.querySelector('#form-error').textContent,/выбор модулей/)
  assert(!f.d.body.textContent.includes('internal-test-value'))
  assert.equal(f.runs().length,0)
  delete f.errors.save
  await f.click('save')
  assert.deepEqual({...f.model.settings.graphics.modules},{textures:true,extra:true})
  f.model.menu=true;await f.update()
  const locked=await f.modules()
  assert(locked('extra').disabled&&locked('textures').disabled)
  f.finish()
}
{
  const f=await fixture(user,seat)
  f.errors.perform='Runtime: SHA-256 https://test.invalid/api/v1/client/session internal-test-value stack trace'
  await f.click('play')
  assert.match(f.d.querySelector('#toast').textContent,/Не удалось/)
  await f.click('diagnostics')
  assert.doesNotMatch(f.d.body.textContent,/Runtime|SHA-256|test.invalid|internal-test-value|stack trace|Диагностика|Подписи выпусков|production:4/)
  assert(!f.d.querySelector('[data-action="report"]'))
  f.finish()
}
for(const rejected of [false,true]){
  const f=await fixture({...user,staff:true},seat)
  await f.click('diagnostics')
  await f.click('report')
  const release=f.defer('report')
  await f.click('send')
  await f.click('back')
  await f.click('settings')
  if(rejected)f.errors.report='Недостаточно прав.'
  await release()
  assert(f.d.querySelector('dialog').open&&f.d.querySelector('#preferences'),'Late report dismissed the settings')
  assert(!f.d.querySelector('#dialog-status'),'Late report wrote into another window')
  f.finish()
}
{
  const f=await fixture({...user,staff:true},seat)
  await f.click('diagnostics')
  assert(f.calls.some(x=>x.cmd==='diagnostics'&&x.args.extended))
  const modal=f.d.querySelector('dialog')
  assert.match(modal.textContent,/Подписи модулей/)
  assert.match(modal.textContent,/12345 · public/)
  assert.match(modal.textContent,/Меньше на 70,0%/)
  assert.match(modal.textContent,/Video <device>/)
  assert(!modal.querySelector('device'))
  await f.click('report')
  f.d.querySelector('#issue').value='graphics'
  await f.click('send')
  assert.deepEqual({...f.calls.find(x=>x.cmd==='report').args},{code:'graphics'})
  f.errors.diagnostics='Недостаточно прав. internal-test-value'
  await f.click('diagnostics')
  assert(!modal.open)
  assert.match(f.d.querySelector('#toast').textContent,/недостаточно прав/i)
  assert(!f.d.body.textContent.includes('internal-test-value'))
  f.finish()
}
console.log('Launcher DOM passed: authorization, server grants, revocation, consent, update, handoff, recovery, module preferences, dependencies, conflicts, staff diagnostics and player privacy.')
