import {defineConfig} from "vite"
export default defineConfig({
    publicDir: "public",
    clearScreen:false,
    server:{strictPort:true,port:1420,fs:{allow:["."]}},
    build:{target:"es2022",reportCompressedSize:false}
})