// Launcher's production bundle in an isolated JS DOM, with the Tauri command boundary mocked.
import {JSDOM, VirtualConsole} from 'jsdom'
import {readFileSync} from 'node:fs'
import {strict as assert} from 'node:assert'
import {setImmediate as tick} from 'node:timers/promises'

const root=new URL('../apps/launcher/dist/',import.meta.url)
const html=readFileSync(new URL('index.html',root),'utf8')
const user={name:'Игрок',steam:'local',staff:false,scope:'launcher'}
const seat={kind:'participant',title:'Тест <a> & GrailWar',event:7}
const server=id=>({id,name:'Сервер '+id,state:'LOBBY',players:1,capacity:128,age:10,
    address:'test.invalid:27015',generation:4,channel:'production'})
async function fixture(identity,play=null,consent=true,auto_update=false){
  const messages=[]
  const vc=new VirtualConsole()
  vc.on('jsdomError',e=>messages.push(e.message))
  const dom=new JSDOM(html,{url:'https://launcher.test/',runScripts:'outside-only',pretendToBeVisual:true,virtualConsole:vc})
  const w=dom.window,d=w.document
  const calls=[],events={},callbacks=[]
  const first=server('A'),second={...server('B'),play}
  const model={settings:{server:'A',auto_update,minimize:true,consent,graphics:{dxvk:false,cef:false},limits:{connections:3,kib_per_sec:0},cache_mib:32,discord:true,interval_secs:0},
    config:{servers:[first,second],news:[],discord:{interval_secs:45},maintenance:false,dxvk:false,cef:false,updater:''},
    problem:null,discord:'unconfigured',activity:'launcher',label:'В лаунчере',progress:null,busy:false,version:'0.1.0'}
  w.HTMLDialogElement.prototype.showModal=function(){this.open=true}
  w.HTMLDialogElement.prototype.close=function(){this.open=false;this.dispatchEvent(new w.Event('close'))}
  w.fetch=()=>{throw Error('Network access was not expected')}
  w.__TAURI_INTERNALS__={
    transformCallback(fn){return callbacks.push(fn)-1},
    invoke:async(cmd,args={})=>{
      calls.push({cmd,args})
      switch(cmd){
        case 'plugin:event|listen':events[args.event]=callbacks[args.handler];return 1
        case 'profile':return identity
        case 'overview':return structuredClone(model)
        case 'diagnostics':return {game:{build:'12345'},installed:[4,'production'],release_keys:1,updater:false}
        case 'save':model.settings=args.settings;return
        case 'perform':return ''
        case 'refresh':case 'page':return
        case 'logout':identity=null;first.play=second.play=null;return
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
  return {d,click,calls,update,model,button,runs,first,second,finish}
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
  assert.match(box.textContent,/sleeping/)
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
  f.model.busy=true;f.model.activity='connecting';f.model.connect='127.0.0.1:27015'
  await f.update()
  await f.click('join-help')
  assert.match(f.d.querySelector('#modal pre').textContent,/^connect 127\.0\.0\.1:27015$/)
  f.finish()
}
const stale=await fixture(user,seat,false)
await stale.click('play')
assert(stale.d.querySelector('[data-action="accept"]'))
stale.second.play={...seat,event:8};await stale.update()
await stale.click('accept')
assert.equal(stale.runs().length,0)
stale.finish()
const auto=await fixture(user,seat,true,true)
await auto.update();await auto.update()
assert.equal(auto.runs().length,1)
auto.second.generation++;await auto.update()
assert.equal(auto.runs().length,2)
assert(auto.runs().every(x=>x.operation==='auto'))
auto.finish()
console.log('Launcher DOM passed: signed out, blocked, seat, GM, admin, auto-selection, one-click, revocation, expired status, consent race, release change, prelaunch and handoff.')
