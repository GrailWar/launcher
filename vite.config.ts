import {defineConfig} from "vite"
import {execFileSync} from "node:child_process"
import {fileURLToPath} from "node:url"

export default defineConfig({
    plugins:[{
        name:"grailwar-public-source",
        apply:"build",
        configResolved({root}){
            const check=fileURLToPath(new URL("./scripts/check-public.mjs",import.meta.url))
            execFileSync(process.execPath,[check,"--vite"],{cwd:root,stdio:"inherit"})
        }
    }],
    publicDir: "public",
    clearScreen:false,
    server:{strictPort:true,port:1420,fs:{allow:["."]}},
    build:{target:"es2022",reportCompressedSize:false}
})
