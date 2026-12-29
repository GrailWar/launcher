// Verify both inputs to the public preflight without writing into a checkout.
import {strict as assert} from 'node:assert'
import {execFileSync,spawnSync} from 'node:child_process'
import {copyFileSync,mkdirSync,mkdtempSync,rmSync,writeFileSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {fileURLToPath} from 'node:url'

const cwd=mkdtempSync(join(tmpdir(),'gw-public-'))
const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^GIT_/i.test(key)))
const git=(...args)=>execFileSync('git',['-c','core.hooksPath=none',...args],{cwd,env,stdio:'pipe'})
const verify=(...blocked)=>{
  const {status,stdout,stderr}=spawnSync(process.execPath,['scripts/check-public.mjs'],{cwd,env,encoding:'utf8'})
  assert.equal(status,blocked.length?1:0,'Unexpected public source check for '+blocked.join(', '))
  assert(!(stdout+stderr).includes('local-test-value'),'File contents leaked into the public check log')
  if(blocked.length)assert.deepEqual(stderr.trim().split(/\r?\n/).slice(1).map(s=>s.trim()).sort(),blocked.sort())
}
try{
  git('init','--quiet','--template=')
  for(const name of ['configs','scripts','public','src-tauri','crates/platform'])mkdirSync(join(cwd,name),{recursive:true})
  for(const file of ['scripts/check-public.mjs','configs/client.json'])copyFileSync(new URL('../'+file,import.meta.url),join(cwd,file))
  git('add','--','scripts/check-public.mjs','configs/client.json')
  verify()
  const paths=['public/operators-staging.json','public/client.json','public/staging.txt','src-tauri/settings.JSON','crates/platform/web2-policy-demo.json']
  for(const path of paths)writeFileSync(join(cwd,path),'{"note":"local-test-value"}')
  verify(...paths)
  // A direct Vite build must stop before it copies public/ into dist/.
  const projectPath=p=>fileURLToPath(new URL('../'+p,import.meta.url))
  writeFileSync(join(cwd,'index.html'),'<title>Public source</title>')
  const bundle=spawnSync(process.execPath,[projectPath('node_modules/vite/bin/vite.js'),'build',cwd,'--config',projectPath('vite.config.ts')],{cwd,env,encoding:'utf8'})
  assert.notEqual(bundle.status,0,'Direct Vite build copied private inputs')
  assert(bundle.stderr.includes('public/operators-staging.json')&&!bundle.stderr.includes('local-test-value'))
  git('add','-f','--',...paths)
  for(const path of paths)rmSync(join(cwd,path))
  verify(...paths)
  git('rm','--cached','--quiet','--',...paths)
  verify()
  console.log('Public source: unexpected JSON and private Bridge data rejected in the worktree and index.')
}finally{
  rmSync(cwd,{recursive:true,force:true})
}
