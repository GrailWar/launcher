import {defineConfig} from "vite"
export default defineConfig({
    publicDir: "../../assets/client",
    clearScreen:false,
    server:{strictPort:true,port:1420,fs:{allow:["../.."]}},
    build:{target:"es2022",reportCompressedSize:false}
})