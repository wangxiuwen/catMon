window.SensorPanel = (function makeSensorPanel() {
  const el = id => document.getElementById(id);
  const colors = {network:'#6be8c6',cpu:'#6de0ff',gpu:'#bd9dff',disk:'#65e1b7',other:'#ff9b8a',ram:'#9fbdff'};
  const symbols = {
    cpu:'M5 5H19V19H5Z M9 9H15V15H9Z M9 2V5 M15 2V5 M9 19V22 M15 19V22 M2 9H5 M2 15H5 M19 9H22 M19 15H22',
    gpu:'M2 5H22V17H2Z M7 17V20H17V17 M9 11a3 3 0 1 0 0 .1 M14 9H18 M14 13H18',
    disk:'M3 14L6 4H18L21 14V20H3Z M3 14H21 M6 17H7 M10 17H11',
    ram:'M2 6H22V17H2Z M6 9V13 M10 9V13 M14 9V13 M18 9V13 M6 17V20 M12 17V20 M18 17V20',
    network:'M7 3V21 M3 17L7 21L11 17 M17 21V3 M13 7L17 3L21 7',
    other:'M10 14V5a2 2 0 0 1 4 0V14a4 4 0 1 1-4 0'
  };
  const names = {
    'GPU Adapter':'适配器温度 · WDDM','Graphics Temperature':'图形核心温度 · AMD','GPU Hot Spot':'热点温度',
    'CPU Temperature':'CPU 温度 · AMD','SoC Temperature':'SoC 温度 · AMD','CPU Clock':'CPU 频率 · AMD',
    'ASIC Power':'芯片功耗 · AMD','CPU Total':'CPU 总负载','CPU Core Max':'最高核心负载',
    'Memory Used':'已用内存','Memory Available':'可用内存','Memory':'使用率',
    'GPU Adapter Fan':'适配器风扇','GPU Fan':'显卡风扇','GPU Core':'GPU 核心','GPU SoC':'GPU SoC',
    'GPU Memory':'显存','GPU Package':'GPU 封装','Package':'CPU 封装','CPU Package':'CPU 封装',
    'Core (Tctl/Tdie)':'CPU 核心 · Tctl/Tdie','Core (Tdie)':'CPU 核心 · Tdie','Core (Tctl)':'CPU 控制 · Tctl',
    'Composite Temperature':'综合温度','Warning Temperature':'警告阈值','Critical Temperature':'临界阈值',
    'Life':'剩余寿命','Data Read':'累计读取','Data Written':'累计写入','Power On Count':'通电次数',
    'Power On Hours':'累计通电','Read Activity':'读取活动','Write Activity':'写入活动','Total Activity':'磁盘活动',
    'Read Rate':'读速','Write Rate':'写速','Available Spare':'可用备用空间','Available Spare Threshold':'备用空间阈值',
    'Percentage Used':'寿命已用','Cores (Average)':'平均频率','Cores (Average Effective)':'平均有效频率',
    'Bus Speed':'总线','D3D 3D':'3D 引擎','D3D Copy':'复制引擎','D3D Video Codec 0':'视频编解码',
    'GPU Memory Used':'已用显存','GPU Memory Total':'显存总量','GPU Memory Free':'可用显存',
    'D3D Dedicated Memory Used':'D3D 专用显存已用','D3D Shared Memory Used':'D3D 共享显存已用',
    'D3D Dedicated Memory Total':'D3D 专用显存总量','D3D Shared Memory Total':'D3D 共享显存总量',
    'D3D Dedicated Memory Free':'D3D 可用专用显存','D3D Shared Memory Free':'D3D 可用共享显存'
  };
  const suffixes = { Temperature:'温度',Power:'功耗',Voltage:'电压',Clock:'频率',Load:'负载',Fan:'转速',Current:'电流',Factor:'倍频' };
  const units = {Temperature:'°C',Power:'W',Load:'%',Level:'%',Voltage:'V',Clock:'MHz',Frequency:'Hz',
    Current:'A',Fan:'RPM',Control:'%',SmallData:'MiB',Data:'GiB',Energy:'mWh',Timing:'ns',Noise:'dBA',Flow:'L/h',Humidity:'%'};
  const records = new Map();
  let snap, groups=[], filter='all', selected='', lastFrame=0, cpuTemp=null, gpu=null, gload=null;
  try {
    const choice = JSON.parse(localStorage.getItem('sensorSelection')||'{}');
    if(['heat','all','cpu','gpu','disk','ram','network','other'].includes(choice.filter)){
      filter=choice.filter; selected=String(choice.selected||'');
    }
  } catch (_) {}
  const isHeat = item => item.type==='Temperature' && !/Warning|Critical|Threshold|Limit|Maximum|Minimum|Resolution/i.test(item.name);
  function label(item) {
    const name = item.name;
    if (name.startsWith('Fan #')) return name.replace('Fan #','风扇 #');
    if (name.startsWith('DIMM #')) return name + ' 温度';
    if (name.startsWith('CPU Core #')) return name.replace('CPU Core #','核心 ')+' · '+(suffixes[item.type]||item.type);
    if (name.startsWith('Temperature #')) return name.replace('Temperature #','测温点 ');
    let s = Object.hasOwn(names,name) ? names[name] : name.replace(/^Core #(\d+)/,'核心 $1').replace(' (Effective)',' · 有效');
    if (/^(GPU (Core|Memory|SoC|Package)|CPU Package|Package|Core #\d+.*|Bus Speed)$/.test(name) && suffixes[item.type]) s += ' ' + suffixes[item.type];
    return s;
  }
  function num(item,value,large=false) {
    if (!Number.isFinite(value)) return '—';
    let unit=units[item.type] || '';
    let prec=item.type==='Voltage'?3:item.type==='Power'&&Math.abs(value)<1?2:/Load|Temperature|Power|Level|Current|Control|Data|Factor/.test(item.type)?1:0;
    const abs=Math.abs(value);
    if (item.type==='Throughput') {
      const n = abs>=1073741824?3:abs>=1048576?2:abs>=1024?1:0;
      value/=1024**n; unit=['B/s','KiB/s','MiB/s','GiB/s'][n]; prec=n?1:0;
    }
    if (item.type==='Data' && abs>=1024) {unit='TiB'; value/=1024;prec=2;}
    if (item.name==='Power On Hours') unit='h';
    if (item.name==='Power On Count') unit='次';
    if (item.name==='Fullscreen FPS') unit='FPS';
    if (item.type==='TimeSpan') unit='s';
    if (Math.abs(value)>=1000 && unit!=='TiB') prec=0;
    const number=value.toFixed(prec).replace(/\.0+$/,'');
    return large?`${number}<small>${unit}</small>`:`${number}${unit?' '+unit:''}`;
  }
  function storeValue(item,group,ts,record) {
    let r=records.get(item.id);
    if (!r) {
      r={id:item.id,lo:item.value,hi:item.value,total:0,count:0,points:[]};
      records.set(item.id,r);
    }
    Object.assign(r,item,{group, label:label(item)});
    if (record || !r.count) {
      r.lo=Math.min(r.lo,item.value);r.hi=Math.max(r.hi,item.value);r.total+=item.value;r.count++;
      r.points.push({ts,v:item.value});
      while (r.points.length>64 || r.points[0]?.ts<ts-120000) r.points.shift();
    }
    return r;
  }
  function series(r,large) {
    if (!r || !r.points.length) return '';
    const now=Date.now(), full=r.points.filter(p=>now-p.ts<=120000);
    if(!full.length) return '';
    const values=full.map(p=>p.v), max=Math.max(...values), min=Math.min(...values);
    const padding=Math.max(({Temperature:2,Load:5,Power:1,Clock:100,Voltage:.05})[r.type]||Math.max(.1,Math.abs(max)*.03),(max-min)*.16);
    const high=max+padding,low=Math.max(min>=0?0:-Infinity,min-padding);
    const width=large?360:232, height=large?140:32;
    const scale=large?120000:58000;
    const pts=full.filter(p=>p.ts>=now-scale);
    if (!pts.length) return '';
    const lines=[];
    let last=0;
    for(const p of pts){
      if(!lines.length || p.ts-last>8500) lines.push([]);
      lines[lines.length-1].push([+(width-width*(now-p.ts)/scale).toFixed(2), +(height-(p.v-low)/(high-low)*height).toFixed(2)]);
      last=p.ts;
    }
    const ink=r.group.color, id=(large?'graph':'spark')+r.id.replace(/\W/g,'');
    const grid=large?[1,35,70,105,139].map(y=>`<path d="M0 ${y} H360" stroke="#333844" stroke-dasharray="3 4"/>`).join(''):'';
    const strokes=lines.map(line=>{
      const path='M'+line.map(p=>p.join(' ')).join(' L');
      return `<path d="${path} L${line.at(-1)[0]} ${height} L${line[0][0]} ${height}Z" fill="url(#${id})"/><path d="${path}" stroke="${ink}" fill="none" stroke-width="${large?2:1.6}" vector-effect="non-scaling-stroke" stroke-linejoin="round"/>`
    }).join('');
    const pt=lines.at(-1).at(-1);
    return `<svg class="sparkline" viewBox="0 -3 ${width+5} ${height+6}" preserveAspectRatio="none" aria-hidden="true"><defs><linearGradient id="${id}" x1="0" x2="0" y1="0" y2="1"><stop offset="0%" stop-color="${ink}" stop-opacity=".28"/><stop offset="100%" stop-color="${ink}" stop-opacity=".015"/></linearGradient></defs>${grid}${strokes}<circle cx="${pt[0]}" cy="${pt[1]}" r="${large?3.6:2.4}" fill="${ink}"/></svg>`;
  }
  function sample(s) {
    snap=s;
    if (el('viewSensors').style.display!=='none') updateLoad();
  }
  function updateLoad() {
    if(!snap) return;
    const fans=groups.flatMap(g=>g.items.filter(i=>i.type==='Fan' && i.value>0)).slice(0,2);
    const cooling=fans.map(f=>'<button data-id="'+esc(f.id)+'" data-fan="true">'+esc(f.label)+'<strong>'+num(f,f.value)+'</strong></button>').join('');
    const mem = snap.mem_total ? snap.mem_used/snap.mem_total*100:0;
    const bar=(key,value,info,color)=>`<div><div class="loadLabel"><span>${key}</span><b>${info}</b></div><div class="loadBar"><i style="width:${Math.max(0,Math.min(100,value))}%;background:${color}"></i></div></div>`;
    el('liveLoad').innerHTML=
      bar('CPU',snap.cpu,snap.cpu.toFixed(1)+'%',colors.cpu)+
      bar('内存',mem,fmtSize(snap.mem_used)+' / '+fmtSize(snap.mem_total),'#67e0b6')+
      (gload?bar('GPU',gload.value,gload.value.toFixed(1)+'%',colors.gpu):'')+
      (cooling?'<div class="fans">'+cooling+'</div>':'')+
      `<div class="loadText"><span>↓ ${fmtRate(snap.rx)}</span><span id="loadNetwork"></span><span>↑ ${fmtRate(snap.tx)}</span></div>`;
    const network=el('loadNetwork');
    network.textContent=snap.net_source || '';
    network.title=snap.net_source || '';
  }
  function restore(archive) {
    if(!archive) return;
    records.clear();
    for (const [id,values] of Object.entries(archive.history)) records.set(id,{id,...values});
    frame({...archive.frame,replay:true});
  }
  function frame({data,replay,ts,source}) {
    const now=ts||Date.now();
    if (!replay && lastFrame===now) return;
    lastFrame=now;
    let disks=0;
    groups=(data.groups||[]).map(g=>{
      const kind=g.type==='Cpu'?'cpu':g.type.startsWith('Gpu')?'gpu':g.type==='Storage'?'disk':g.type==='Memory'?'ram':g.type==='Network'?'network':'other';
      const color=kind==='disk'&&disks++%2?'#ffb375':colors[kind];
      return {name:g.name,kind,color,items:g.items};
    });
    const order=['cpu','gpu','ram','disk','network','other'];
    groups.sort((a,b)=>order.indexOf(a.kind)-order.indexOf(b.kind));
    // Keep the CPU temperature and the initial selection visible above per-core rows.
    const cpuIndex = groups.findIndex(g=>g.kind==='cpu' && g.items.some(isHeat));
    if (cpuIndex>0) groups.unshift(...groups.splice(cpuIndex,1));
    const active = new Set(groups.flatMap(g=>g.items.map(i=>i.id)));
    for (const id of records.keys()) if (!active.has(id)) records.delete(id);
    // Rust records per-thread values even when the panel itself is not loaded.
    for(const group of groups){
      const data=group.items;
      group.items=data.filter(i=>Number.isFinite(i.value)).map(i=>storeValue(i,group,now,!replay));
      const rank=i=>i.name==='Core (Tctl/Tdie)'?0:isHeat(i)?1:i.type==='Fan'?2:i.name==='Package'?3:4;
      group.items.sort((a,b)=>rank(a)-rank(b));
    }
    const cpuReadings=groups.filter(g=>g.kind==='cpu').flatMap(g=>g.items).filter(isHeat);
    cpuTemp=cpuReadings.find(i=>['Core (Tctl/Tdie)','CPU Package','CPU Temperature'].includes(i.name)) ||
      cpuReadings.sort((a,b)=>b.value-a.value)[0];
    gpu=groups.find(g=>g.kind==='gpu');
    gload=gpu?.items.find(i=>i.type==='Load'&&['GPU 负载','GPU Core','D3D 3D'].includes(i.name));
    el('liveState').className='ok';
    el('sensorSource').textContent=source || '系统计数器';
    el('liveState').textContent=window.__TAURI__ ? '实时监控 · 2 秒' : '浏览器演示 · 模拟数据';
    if (el('viewSensors').style.display!=='none') render();
    else if(el('viewMon').style.display!=='none') el('temps').textContent=temperatures();
  }
  function pick(group) {
    if(group.kind==='cpu') return cpuTemp || group.items.find(i=>i.id==='cpu/total') || group.items[0];
    if(group.kind==='gpu') return group.items.find(i=>i.name==='GPU Adapter') || group.items.find(isHeat) || gload || group.items[0];
    return group.items.find(isHeat) || group.items[0];
  }
  function cards() {
    const cards = el('meterCards');
    const primary = ['cpu','gpu','ram','disk','network','other']
      .map(kind=>groups.find(g=>g.kind===kind && g.items.length)).filter(Boolean).slice(0,4);
    cards.style.setProperty('--columns',String(primary.length || 1));
    cards.innerHTML=primary.map(g=>{
      const r=pick(g);
      const sym=symbols[g.kind];
      return `<button class="sCard ${selected===r.id?'active':''}" data-id="${esc(r.id)}" style="--accent:${g.color}">
        <div class="cardTitle"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="${sym}"/></svg><span>${esc(g.name)}</span></div>
        <div class="cardVal">${num(r,r.value,true)}</div><span class="cardHint">${esc(r.label)}</span>${series(r,false)}</button>`;
    }).join('');
  }
  function detail(r){
    if(!r) {
      for(const id of ['focusName','focusValue','sensorGraph','extremes']) el(id).replaceChildren();
      el('focusDevice').textContent='系统未提供此类读数';
      return;
    }
    el('focusDevice').textContent=r.group.name;
    el('focusName').textContent=r.label;
    el('focusValue').style.setProperty('--accent',r.group.color);
    el('focusValue').innerHTML=num(r,r.value,true);
    el('sensorGraph').innerHTML=series(r,true);
    el('extremes').innerHTML=[['最低',r.lo],['平均',r.total/r.count],['最高',r.hi]].map(([k,v])=>`<div><small>${k}</small><b>${num(r,v)}</b></div>`).join('');
  }
  function render(){
    if(!groups.length) return;
    const view=groups.filter(g=>filter==='all'||filter==='heat'||filter===g.kind||(filter==='other'&&g.kind==='network')).map(g=>({...g,items:g.items.filter(r=>filter!=='heat'||isHeat(r))})).filter(g=>g.items.length);
    const rows=view.flatMap(g=>g.items);
    if(!rows.some(i=>i.id===selected)) selected=((filter==='heat'||filter==='all'||filter==='cpu')&&cpuTemp?cpuTemp:rows[0])?.id||'';
    const body=el('sensorRows');
    const top=body.scrollTop;
    body.innerHTML=view.map(g=>`<div style="--accent:${g.color}"><div class="devName">${esc(g.name)}</div>`+
      g.items.map(i=>`<button class="sensorRow ${i.id===selected?'active':''}" data-id="${esc(i.id)}" title="${esc(i.name+' · '+i.type)}"><span>${esc(i.label)}</span><span>${num(i,i.value)}</span><span>${num(i,i.lo)}</span><span>${num(i,i.hi)}</span></button>`).join('')+'</div>').join('')||'<div class="emptySensor">系统未提供此类读数</div>';
    body.scrollTop=top;
    el('sensorCount').textContent=`${rows.length} 个读数 · 点选查看趋势`;
    el('sensorNote').textContent=cpuTemp?'每 2 秒采样 · 统计自此读数出现或上次重置起计算。':'当前未读到 CPU 温度，处理器卡片显示使用率。';
    document.querySelectorAll('[data-kind]').forEach(b=>b.classList.toggle('active',b.dataset.kind===filter));
    cards(); detail(records.get(selected)); updateLoad();
  }
  function temperatures(){
    if(Date.now()-lastFrame>12000) return '等待读数';
    return groups.map(g=>[g,g.items.find(isHeat)]).filter(([,r])=>r).map(([g,r])=>g.name+' '+num(r,r.value)).join(' · ')||'系统未提供';
  }
  el('viewSensors').addEventListener('click',e=>{
    const b=e.target.closest('button'); if(!b) return;
    if(b.dataset.id){
      selected=b.dataset.id;
      if (b.classList.contains('sCard') || b.dataset.fan) { const kind=records.get(selected).group.kind; filter=kind==='network'?'other':kind; el('sensorRows').scrollTop=0; }
    }else if(b.dataset.kind) {filter=b.dataset.kind;selected='';el('sensorRows').scrollTop=0;}
    else if(b.id==='resetRange'){
      if(window.__TAURI__){
        window.__TAURI__.core.invoke('reset_sensor_history').then(restore).catch(console.error);
        return;
      }
      for(const r of records.values()){r.lo=r.hi=r.total=r.value;r.count=1;r.points=[{ts:Date.now(),v:r.value}];}
    }else return;
    render();
    try { localStorage.setItem('sensorSelection',JSON.stringify({filter,selected})); } catch (_) {}
  });
  setInterval(()=>{
    if(Date.now()-lastFrame<12000) return;
    if(!groups.length && el('liveState').textContent==='等待读数')return;
    el('liveState').className='';el('liveState').textContent='等待读数'; groups=[];records.clear();cpuTemp=gpu=gload=null;
    for(const id of ['meterCards','sensorRows','extremes','sensorCount','focusName','sensorGraph','focusValue']) el(id).replaceChildren();
    el('focusDevice').textContent='暂时没有传感器数据';
    el('sensorNote').textContent='如长时间无读数，请退出并重新打开 CatMon。';
  },4000);
  return {sample,frame,restore,render,temperatures};
})();
