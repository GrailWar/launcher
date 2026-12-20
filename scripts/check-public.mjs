// Read-only preflight for the standalone launcher. Report paths, never secret values.
import {existsSync, readFileSync, readdirSync, lstatSync, realpathSync} from 'node:fs'
import {execFileSync} from 'node:child_process'
import {dirname, join, relative, sep} from 'node:path'
import {fileURLToPath} from 'node:url'

const root=realpathSync(join(dirname(fileURLToPath(import.meta.url)), '..'))
const failures=new Set()
const blocked=path=>failures.add(path)
const allowed=/^(?:\.github\/workflows\/launcher\.yml|\.gitignore|\.gitattributes|README\.md|LICENSE|Cargo\.(?:lock|toml)|package(?:-lock)?\.json|tsconfig\.json|configs\/(?:client|launcher-updater)\.json|apps\/(?:launcher|shared)\/.+|assets\/(?:client|discord)\/.+|docs\/[^/]+\.md|crates\/(?:gwp|gwp-ffi|session|platform|presence)\/.+|native\/client-runtime\/.+|tests\/(?:launcher-dom\.mjs|loopback\.rs|ffi\.cpp)|fuzz\/(?:build\.rs|Cargo\.(?:lock|toml)|fuzz_targets\/package\.rs)|scripts\/(?:check-public\.mjs|build\.ps1|test-windows-install\.ps1))$/
const generated=/^(?:\.git|\.tools|node_modules|target|out|apps\/launcher\/(?:dist|src-tauri\/gen)|fuzz\/(?:target|artifacts|corpus))(?:\/|$)/
const allowedFile=/\.(rs|lock|toml|cpp|h|ts|mjs|html|css|json|woff2|png|ico|txt|nsh|md|ps1|yml|pub|expected|gwp)$/i
const privateMaterial=/-----BEGIN (?:OPENSSH |RSA |EC |ENCRYPTED )?PRIVATE KEY-----|github_pat_[A-Za-z0-9_]{25,}|gh[pousr]_[A-Za-z0-9_]{28,}|(?:GW_BUILDER_TOKEN|TAURI_SIGNING_PRIVATE_KEY)\s*=\s*['"]?[A-Za-z0-9+/=_-]{22,}|"signing_seed"\s*:\s*"[a-fA-F0-9]{64}"|discord(?:app)?\.com\/api\/webhooks\/\d{10,}\//
function verify(name,read) {
  if(!allowed.test(name)||generated.test(name)||(!allowedFile.test(name)&&!['.gitattributes','.gitignore','LICENSE'].includes(name))
      ||name.split('/').some(s=>['..','server','web-main','content','dev','publisher','GrailWar-main'].includes(s))
      ||(/\.(pub|gwp|expected)$/.test(name)&&!name.startsWith('crates/gwp/vectors/v1/'))
      ||/(^|\/)(?:client-github|client\.server|builder|secrets?|db|web2-bridge|client-launcher)\./i.test(name)) {
    return blocked(name)
  }
  if(/\.(png|ico|gwp|woff2)$/i.test(name)) return
  const body=read().toString('utf8')
  if(privateMaterial.test(body))blocked(name)
  if(name==='Cargo.lock' && /name = "(?:gw-publisher|grailwar-publisher|gwp-cli)"/.test(body)) blocked(name)
  if(name==='configs/client.json'){
    const o=JSON.parse(body)
    if(Object.keys(o).sort().join(',')!=='manifest_keys,mirrors,origin,updater_key'
       || !/^https:\/\/(?:[a-z0-9-]+\.)*grailwar\.ru$/.test(o.origin)
       || !Array.isArray(o.manifest_keys)||o.manifest_keys.some(k=>!(/^[a-f0-9]{64}$/.test(k)))
       || !Array.isArray(o.mirrors)||o.mirrors.some(k=>!(/^[a-z0-9.-]+$/.test(k)))
       || typeof o.updater_key!=='string')blocked(name)
    if(o.updater_key){
      const lines=Buffer.from(o.updater_key,'base64').toString('ascii').trim().split(/\r?\n/)
      if(lines.length!==2||!lines[0].startsWith('untrusted comment: minisign public key: ')||Buffer.from(lines[1],'base64').length!==42) blocked(name)
    }
  }
}
let count=0
function walk(dir) {
  for(const entry of readdirSync(dir,{withFileTypes:true})){
    const abs=join(dir,entry.name)
    const rel=relative(root,abs).split(sep).join('/')
    if(generated.test(rel)) continue
    const st=lstatSync(abs)
    if(st.isSymbolicLink() || !realpathSync(abs).startsWith(root+sep)) {blocked(rel);continue}
    if(st.isDirectory()){walk(abs);continue}
    if(!st.isFile()||st.size>8*1024*1024){blocked(rel);continue}
    verify(rel,()=>readFileSync(abs));count++
  }
}
walk(root)
// Include the index even if a tracked file was removed or sanitized in the worktree.
if(existsSync(join(root,'.git'))){
  const git=(...args)=>execFileSync('git',['-C',root,...args],{maxBuffer:10*1024*1024})
  for(const line of git('ls-files','--stage','-z').toString('utf8').split('\0').filter(Boolean)) {
    const m=/^100(?:644|755) ([0-9a-f]{40,64}) 0\t(.+)$/.exec(line)
    if(!m){blocked('invalid index mode or unresolved conflict');continue}
    verify(m[2],()=>git('cat-file','blob',m[1]))
  }
}
if(!count||!existsSync(join(root,'configs/client.json')))blocked('missing public configuration')
if(failures.size) {
  console.error('Public launcher preflight failed. Review these paths:')
  for(const p of failures) console.error('  '+p)
  process.exitCode=1
} else console.log('Launcher source boundary OK ('+count+' workspace files)')