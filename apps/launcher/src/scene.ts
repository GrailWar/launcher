// Static geometry and deterministic lights. There is no canvas render loop.
const turn=(n:number,v:string)=>`<g transform="rotate(${n})">${v}</g>`
const series=(n:number,fn:(i:number)=>string)=>Array.from({length:n},(_,i)=>fn(i)).join('')
const star='M0-12 1.5-2 9 0 1.5 2 0 12-1.5 2-9 0-1.5-2Z'
function halo(){
  const ring=(r:number,attributes='')=>`<circle r="${r}" ${attributes}/>`
  const ticks=series(240,i=>turn(i*1.5,`<path d="M0-306v${i%10===0?18:i%5===0?12:5}" opacity="${i%10===0?1:.54}"/>`))
  const major=series(12,i=>turn(30*i,`<path d="M-19-317h38M0-339v14m0 53v25" opacity=".8"/><path d="M0-323l4 6-4 6-4-6zM0-302l4 12-4 13-4-13z" fill="#efcb86" stroke="none"/><circle cy="-263" r="3" fill="#ffdf96"/>`))
  const seals=series(6,i=>turn(60*i+15,`<path d="M-113-221Q-49-183-26-228 M113-221Q49-183 26-228" opacity=".7"/><g transform="translate(0 -232)"><circle r="23"/><circle r="19"/><path d="${star}" fill="#f3d9a8"/></g>`))
  const rays=series(8,i=>turn(i*45+18,'<path d="M0-410v780M-6-355 0-374 6-355" opacity=".38"/>'))
  return `<svg class="halo" viewBox="-390 -390 780 780" fill="none" stroke="#e9c77f">
    <g opacity=".54">${ring(363,'stroke-dasharray="1 9"')}${ring(358,'stroke-width=".6"')}${ring(332,'stroke-width=".7"')}${rays}</g>
    <g transform="rotate(13)" opacity=".8">${ring(317)}${ring(310,'stroke-width="2"')}${ticks}${major}
      ${ring(277)}${ring(270,'stroke-dasharray="18 4 2 4" opacity=".68"')}${ring(259,'stroke-width="1.5"')}
      <path d="M0-258 223 129H-223Z M0 258 223-129H-223Z" opacity=".6"/>
      ${ring(212)}${ring(204,'stroke-width=".6"')}${ring(174,'stroke-dasharray="4 7"')}
      <g stroke="#e67f65" opacity=".72"><path d="M0-195 114 158-185-60H185L-114 158Z"/><circle r="195"/></g>
      ${seals}
    </g>
    <g fill="#ffebb0" stroke="none">${series(6,i=>turn(i*60+13,`<path d="${star}" transform="translate(0 -317) scale(1.7)"/>`))}</g>
  </svg>`
}
function lights(){
  let seed=501
  const rand=()=>((seed=seed*16807%2147483647)/2147483647)
  const buildings=series(3,layer=>{
    let x=-12,blocks=''
    while(x<1500){
      const w=Math.round(12+rand()*(26+layer*11))
      const h=Math.round((rand()**2*141+52)*(1-layer*.23)+rand()*28)
      const y=260-h
      let block=`M${x} 260V${y}h${w}V260Z`
      if(rand()<.45)block+=`M${x+3} ${y}v-6h${Math.floor(w*.5)}v6Z`
      if(rand()<.18)block+=`M${x+8} ${y}v-22h1v22Z`
      blocks+=`<path d="${block}"/>`
      let glow=''
      for(let j=5;j<w-3;j+=6)for(let k=y+7;k<250;k+=9){
        if(rand()<.13)glow+=`M${j+x} ${k}h2v3h-2Z`
      }
      blocks+=`<path fill="${rand()>.24?'#eabb72':'#b2d8fa'}" opacity="${(rand()*.45+.2).toFixed(2)}" d="${glow}"/>`
      x+=w+Math.floor(rand()*5)
    }
    return `<g fill="${['#223552','#142436','#0a121f'][layer]}" opacity="${[.55,.8,.93][layer]}">${blocks}</g>`
  })
  const specks=series(158,i=>{
    const x=Math.floor(rand()*1500),y=Math.floor(rand()*700)
    return `<path d="${star}" transform="translate(${x} ${y}) scale(${i%21===0?.73:(rand()*.24+.05).toFixed(2)})" opacity="${(rand()*.7+.2).toFixed(2)}"/>`
  })
  return `<svg class="horizon" preserveAspectRatio="none" viewBox="0 0 1500 260">${buildings}</svg>
      <svg class="sky" viewBox="0 0 1500 700" fill="#f9da9c" preserveAspectRatio="none">${specks}</svg>`
}
export function scene(){
  return `${lights()}<div class="orbit">${halo()}</div>
    <div class="figure"><img src="/character.png" draggable="false" alt=""></div>
    <div class="mist"></div>
    <svg class="embers" viewBox="0 0 1200 620" preserveAspectRatio="xMidYMax slice">
      <g fill="#ffdf94">${[[602,380,.45],[742,302,.4],[817,551,.7],[1035,420,.42],[1122,159,.6],[738,434,.9],[661,556,.5],[1190,470,1.1],[1072,525,.84],[572,271,.34],[420,586,.42]].map(([x,y,s])=>`<path d="${star}" transform="translate(${x} ${y}) rotate(24) scale(${s})"/>`).join('')}</g>
    </svg>`
}