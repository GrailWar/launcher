// Read-only preflight for the standalone launcher. Report paths, never secret values.
import {existsSync, readFileSync, readdirSync, lstatSync, realpathSync} from 'node:fs'
import {execFileSync} from 'node:child_process'
import {createHash} from 'node:crypto'
import {dirname, join, relative, sep} from 'node:path'
import {fileURLToPath} from 'node:url'

// Vite can be invoked with a root other than the config's own directory.
const vite=process.argv.length===3&&process.argv[2]==='--vite'
const root=realpathSync(vite?process.cwd():join(dirname(fileURLToPath(import.meta.url)), '..'))
const failures=new Set()
const blocked=path=>failures.add(path)
const allowed=/^(?:\.github\/workflows\/launcher\.yml|\.gitignore|\.gitattributes|README\.md|LICENSE|Cargo\.(?:lock|toml)|package(?:-lock)?\.json|tsconfig\.json|configs\/(?:client|launcher-updater)\.json|(?:src|src-tauri|assets\/discord)\/.+|index\.html|vite\.config\.ts|docs\/[^/]+\.md|crates\/(?:gwp|gwp-ffi|session|platform|presence)\/.+|tests\/(?:launcher-dom\.mjs|public-source\.mjs|ffi\.cpp)|fuzz\/(?:build\.rs|Cargo\.(?:lock|toml)|fuzz_targets\/package\.rs)|scripts\/(?:check-public\.mjs|build\.ps1|test-windows-install\.ps1))$/
// Vite copies the entire public directory, including untracked files.
const artwork=/^public\/(?:[a-z0-9_-]+\.png|fonts\/(?:[a-z0-9-]+\.woff2|(?:Onest|Unbounded)-OFL\.txt))$/
const publicJSON=new Set([
  'package.json','package-lock.json','tsconfig.json','configs/client.json','configs/launcher-updater.json',
  'src-tauri/tauri.conf.json','src-tauri/capabilities/default.json',
  'crates/gwp/vectors/v1/protected.envelope.json','crates/gwp/vectors/v1/protected.index.json',
  'crates/gwp/vectors/v1/raw.envelope.json','crates/gwp/vectors/v1/raw.index.json'
])
const generated=/^(?:\.git|\.tools|node_modules|target|out|dist|src-tauri\/gen|fuzz\/(?:target|artifacts|corpus))(?:\/|$)/
const allowedFile=/\.(rs|lock|toml|cpp|h|ts|mjs|html|css|json|woff2|png|ico|txt|nsh|md|ps1|yml|pub|expected|gwp)$/i
const privateMaterial=/-----BEGIN (?:OPENSSH |RSA |EC |ENCRYPTED )?PRIVATE KEY-----|github_pat_[A-Za-z0-9_]{25,}|gh[pousr]_[A-Za-z0-9_]{28,}|(?:GW_BUILDER_TOKEN|TAURI_SIGNING_PRIVATE_KEY)\s*=\s*['"]?[A-Za-z0-9+/=_-]{22,}|"signing_seed"\s*:\s*"[a-fA-F0-9]{64}"|discord(?:app)?\.com\/api\/webhooks\/\d{10,}\//
const maxFile=8*1024*1024
function publicConfiguration(body) {
  // JSON.parse can echo parts of an accidentally supplied private sidecar.
  let o
  try {o=JSON.parse(body)} catch {return false}
  if(!o || typeof o!=='object' || Object.keys(o).sort().join(',')!=='manifest_keys,mirrors,origin,package_keys,updater_key'
      || typeof o.origin!=='string' || !/^https:\/\/(?:[a-z0-9-]+\.)*grailwar\.ru$/.test(o.origin)
      || !Array.isArray(o.manifest_keys)|| !Array.isArray(o.package_keys)
      || o.manifest_keys.length>16 || o.package_keys.length>32
      || [...o.manifest_keys,...o.package_keys].some(k=>typeof k!=='string'||!(/^[a-f0-9]{64}$/.test(k))||/^0+$/.test(k))
      || new Set([...o.manifest_keys,...o.package_keys]).size!==o.manifest_keys.length+o.package_keys.length
      || !Array.isArray(o.mirrors)||o.mirrors.length>16||o.mirrors.some(k=>typeof k!=='string'||!(/^[a-z0-9.-]+$/.test(k)))
      || typeof o.updater_key!=='string'||o.updater_key.length>512) return false
  if(!o.updater_key) return true
  const raw=Buffer.from(o.updater_key,'base64')
  const lines=raw.toString('utf8').trimEnd().split(/\r?\n/)
  if(raw.toString('base64')!==o.updater_key || lines.length!==2 || !lines[0].startsWith('untrusted comment: minisign public key: '))return false
  const key=Buffer.from(lines[1],'base64')
  return key.length===42 && key.toString('base64')===lines[1] && key.subarray(0,2).equals(Buffer.from('Ed'))
}
function verify(name,read) {
  if(!(allowed.test(name)||artwork.test(name))||generated.test(name)||(!allowedFile.test(name)&&!['.gitattributes','.gitignore','LICENSE'].includes(name))
      ||(/\.json$/i.test(name)&&!publicJSON.has(name))
      ||name.split('/').some(s=>['..','server','web-main','content','dev','publisher','grailwar-main','gamemode','runtime','client-runtime'].includes(s.toLowerCase()))
      ||(/\.(pub|gwp|expected)$/i.test(name)&&!name.startsWith('crates/gwp/vectors/v1/'))
      ||/(^|\/)web2-policy[.-]/i.test(name)
      ||/(^|\/)(?:client-github|client\.server|builder|secrets?|db|web2-bridge|client-launcher|game-db|package-keys|security|backup|npd)\.|\.secrets\.json$/i.test(name)) {
    return blocked(name)
  }
  if(/\.gwp$/i.test(name)){
    const data=read()
    const hash=createHash('sha256').update(data).digest('hex')
    if(data.length>64*1024 || name!==`crates/gwp/vectors/v1/${hash}.gwp`)blocked(name)
    return
  }
  if(/\.(png|ico|woff2)$/i.test(name)) return
  const body=read().toString('utf8')
  if(privateMaterial.test(body))blocked(name)
  if(name==='Cargo.lock' && /name = "(?:gw-publisher|grailwar-publisher|gwp-cli)"/.test(body)) blocked(name)
  if(name==='configs/client.json'&&!publicConfiguration(body))blocked(name)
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
    if(!st.isFile()||st.size>maxFile){blocked(rel);continue}
    verify(rel,()=>readFileSync(abs));count++
  }
}
walk(root)
if(!vite&&process.argv.length>2){
  try {
    const file=process.argv[2], st=lstatSync(file)
    if(process.argv.length!==3||!st.isFile()||st.size>65536||!publicConfiguration(readFileSync(file,'utf8')))blocked('public build configuration')
  } catch {blocked('public build configuration')}
}
// Include the index even if a tracked file was removed or sanitized in the worktree.
if(existsSync(join(root,'.git'))){
  const git=(args,input)=>{
    try {return execFileSync('git',['-C',root,...args],{input,maxBuffer:32*1024*1024,stdio:'pipe'})}
    catch {throw Error('Cannot inspect the Git index. Check Git and the staged file sizes.')}
  }
  const index=[]
  for(const line of git(['ls-files','--stage','-z']).toString('utf8').split('\0').filter(Boolean)) {
    const m=/^100(?:644|755) ([0-9a-f]{40,64}) 0\t(.+)$/.exec(line)
    if(!m){blocked('invalid index mode or unresolved conflict');continue}
    index.push({hash:m[1],name:m[2]})
  }
  // Read every staged blob in one process. Parse lengths in bytes, including
  // binary data; neither the object stream nor its contents belong in logs.
  const blobs=git(['cat-file','--batch'],index.map(v=>v.hash+'\n').join(''))
  let at=0
  for(const {hash,name} of index){
    const end=blobs.indexOf(10,at)
    const header=end<0?null:/^([0-9a-f]{40,64}) blob (\d+)$/.exec(blobs.toString('ascii',at,end))
    if(!header||header[1]!==hash)throw Error('Cannot read staged file: '+name)
    const size=Number(header[2]),start=end+1
    at=start+size
    if(blobs[at]!==10)throw Error('Incomplete staged file: '+name)
    if(size>maxFile)blocked(name)
    else verify(name,()=>blobs.subarray(start,at))
    at++
  }
  if(at!==blobs.length)throw Error('Unexpected Git object data')
}
if(!count||!existsSync(join(root,'configs/client.json')))blocked('missing public configuration')
if(failures.size) {
  console.error('Public launcher preflight failed. Review these paths:')
  for(const p of failures) console.error('  '+p)
  process.exitCode=1
} else console.log('Launcher source boundary OK ('+count+' workspace files)')
