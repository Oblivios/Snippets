// The settings page. Edits stay in the page until Save; Undo and Redo walk the SAVED
// versions, which Snippets keeps beside the settings file. Every address is relative, so
// each request carries the page's token. No inline handlers: the page's rules forbid them,
// so every click, key and input goes through the listeners at the end of this file.
"use strict";
(function(){
const S={view:null,cfg:null,saved:"",filter:"",err:null,chipErr:null,loadErr:null,gone:false,
  busy:false,tryText:"",tryRes:null,tryT:0,trySeq:0,k:0,drag:null,ui:{},painting:false};
const $=q=>document.querySelector(q);
const esc=s=>String(s??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));
const GONE="This page has closed: it stops after 10 minutes without use. Open Settings... from the Snippets tray icon, or run snippets settings, to get a new one.";

// ── talking to Snippets ──
async function get(path){
  let r;
  try{r=await fetch(path,{cache:"no-store"});}catch(e){S.gone=true;throw new Error(GONE);}
  let j=null;try{j=await r.json();}catch(e){}
  if(!j)throw new Error("Snippets answered something unreadable ("+r.status+").");
  return j;
}
async function post(path,body){
  let r;
  try{r=await fetch(path,{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(body||{})});}
  catch(e){S.gone=true;return {ok:false,j:{error:GONE}};}
  let j=null;try{j=await r.json();}catch(e){}
  return {ok:r.ok&&!!j&&j.ok!==false,status:r.status,j:j||{error:"Snippets answered something unreadable ("+r.status+")."}};
}
function toast(title,text,kind){
  const t=document.createElement("div");
  t.className="toast"+(kind?" "+kind:"");
  t.innerHTML="<b>"+esc(title)+"</b>"+esc(text||"");
  $("#toasts").appendChild(t);
  setTimeout(()=>t.remove(),kind==="bad"?6000:3200);
}

// ── loading and the working copy ──
async function load(){
  try{
    const v=await get("api/config");
    if(v.ok===false)throw new Error(v.error||"the settings did not load");
    // Back on the page with edits in hand: keep them, refresh what is around them. A save
    // then tells whether the file changed underneath.
    if(S.view&&dirty()){
      S.view.stats=v.stats;S.view.state=v.state;S.view.can_undo=v.can_undo;S.view.can_redo=v.can_redo;
      S.view.fresh=v.revision!==S.view.revision;
    }else take(v);
    S.ui=v.ui||{};S.loadErr=null;S.gone=false;
  }catch(e){S.loadErr=String(e&&e.message||e);}
  paint();
}
function take(v){
  S.view=v;S.err=null;S.chipErr=null;
  const c=JSON.parse(JSON.stringify(v.config||{}));
  c.version=c.version||1;c.settings=c.settings||{};
  c.snippets=(c.snippets||[]).map(s=>({id:s.id||"",triggers:(s.triggers||[]).slice(),
    text:s.text||"",note:s.note||"",_k:++S.k}));
  S.cfg=c;S.saved=JSON.stringify(out());
}
function out(){
  const c=S.cfg;
  return {version:c.version,settings:{...c.settings},
    snippets:c.snippets.map(s=>({id:s.id,triggers:s.triggers.slice(),text:s.text,note:s.note}))};
}
function dirty(){return !!(S.view&&S.cfg)&&JSON.stringify(out())!==S.saved;}
function snip(k){return S.cfg?S.cfg.snippets.find(s=>s._k===k):null;}

// ── painting ──
// A full repaint keeps the field you are in: every field carries data-fk, and the one
// that had the caret gets it back at the same place. Typing in a text never repaints.
function paint(){
  const host=$("#app");if(!host)return;
  const ae=document.activeElement,fk=ae&&host.contains(ae)&&ae.dataset?ae.dataset.fk:null;
  let ss=null,se=null;
  try{if(fk&&ae.selectionStart!==undefined&&ae.type!=="number"){ss=ae.selectionStart;se=ae.selectionEnd;}}catch(e){}
  const y=window.scrollY;
  S.painting=true;                     // removing a focused field fires a blur: see chipBlur
  try{host.innerHTML=html();}finally{S.painting=false;}
  host.querySelectorAll("textarea.ta").forEach(grow);
  const img=host.querySelector(".popimg");
  if(img)img.addEventListener("error",()=>img.remove(),{once:true});
  if(fk){const el=host.querySelector('[data-fk="'+fk+'"]');
    if(el){el.focus({preventScroll:true});try{if(ss!==null)el.setSelectionRange(ss,se);}catch(e){}}}
  window.scrollTo(0,y);
}
function grow(el){el.style.height="auto";el.style.height=(el.scrollHeight+2)+"px";}
function barPaint(){const b=$("#bar");if(b)b.innerHTML=bar();}
function focusField(fk){const el=document.querySelector('#app [data-fk="'+fk+'"]');if(el)el.focus();}

function html(){
  if(!S.view)return S.loadErr?'<p class="warn bad">'+esc(S.loadErr)+'</p>':'<p class="empty">Reading the settings...</p>';
  const v=S.view,st=v.state||{};
  let h='<header class="top"><h1>Snippets<span>Settings</span></h1>'+
    '<div class="file">Settings file: <code>'+esc(v.path)+'</code></div></header>';
  h+='<div class="bar" id="bar">'+bar()+'</div>';
  if(S.gone||S.loadErr)h+='<p class="warn bad" role="alert">'+esc(S.gone?GONE:S.loadErr)+'</p>';
  if(v.unreadable)h+='<p class="warn bad">'+esc(v.unreadable)+' Saving from here replaces it.</p>';
  if(st.running&&st.config_ok===false)h+='<p class="warn">Snippets could not read the saved file and keeps the version before it. '+esc(st.config_error||"")+'</p>';
  if(v.fresh&&dirty())h+='<p class="warn">The file was changed outside this page since you started editing. Saving will ask you to load it first.</p>';
  if(S.err)h+='<p class="warn bad" role="alert">Not saved. '+esc(S.err.error||"")+
    (S.err.stale?' <button data-act="reload">Load the file\'s version</button>':"")+'</p>';
  return h+ledger();
}

function when(iso){
  const t=Date.parse(iso);if(isNaN(t))return "";
  const d=new Date(t),p=n=>String(n).padStart(2,"0");
  const day=d.toDateString()===new Date().toDateString()?"":d.getDate()+" "+d.toLocaleString("en",{month:"short"})+", ";
  return day+p(d.getHours())+":"+p(d.getMinutes());
}
function ago(iso){
  if(!iso)return "";const t=Date.parse(iso);if(isNaN(t))return "";
  const m=Math.max(0,(Date.now()-t)/60000);
  if(m<1)return "just now";if(m<60)return Math.round(m)+" min ago";
  if(m<1440)return Math.round(m/60)+" h ago";
  const d=Math.round(m/1440);return d===1?"yesterday":d+" days ago";
}
function bar(){
  const v=S.view||{},st=v.state||{},d=dirty(),run=!!st.running,b=S.busy?" disabled":"";
  const why=(can,none,yes)=>d?"Save or discard your edits first":can?yes:none;
  const word=run?(st.paused?"Running, paused from the tray":"Running"):(st.stopped?"Quit from the tray":"Not running");
  let h='<div class="stat"><span class="dot'+(run?(st.paused?" half":" on"):"")+'"></span><b>'+word+'</b>'+
    (run&&st.started&&when(st.started)?'<span class="dim">since '+esc(when(st.started))+'</span>':"")+
    (run?"":'<button data-act="start"'+b+' title="Start Snippets on this settings file">Start</button>')+'</div>';
  h+='<div class="save">'+(d?'<span class="unsaved">Unsaved changes</span>':"")+
    '<button data-act="undo"'+(d||!v.can_undo||S.busy?" disabled":"")+' title="'+why(v.can_undo,"No earlier saved version","Back to the version before the last save")+'">Undo</button>'+
    '<button data-act="redo"'+(d||!v.can_redo||S.busy?" disabled":"")+' title="'+why(v.can_redo,"Nothing was undone","Forward to the version you undid")+'">Redo</button>'+
    '<button data-act="discard"'+(d&&!S.busy?"":" disabled")+' title="Throw away the edits since the last save">Discard</button>'+
    '<button class="acc" data-act="save"'+(d&&!S.busy?"":" disabled")+' title="Ctrl+S">Save</button></div>';
  return h;
}

// ── the pieces of the page ──
function shown(){
  const q=S.filter.trim().toLowerCase();
  if(!q)return S.cfg.snippets;
  return S.cfg.snippets.filter(s=>s.triggers.some(t=>t.toLowerCase().includes(q))||
    s.text.toLowerCase().includes(q)||s.note.toLowerCase().includes(q));
}
function use(s){const u=((S.view.stats||{}).uses||{})[s.id];return u&&u.n?u:{n:0,last:null};}
function chips(s){
  const k=s._k,e=S.chipErr&&S.chipErr.k===k?S.chipErr.msg:"";
  return '<div class="chips" data-chips="'+k+'">'+
    s.triggers.map((t,i)=>'<span class="chip'+(i?"":" main")+'" title="'+(i?"alias":"main trigger")+'">'+esc(t)+
      '<button class="x" data-act="trigdel" data-k="'+k+'" data-i="'+i+'" aria-label="Remove '+esc(t)+'">&#x2715;</button></span>').join("")+
    '<input class="chipin" data-fk="c'+k+'" data-k="'+k+'" spellcheck="false" autocomplete="off" autocapitalize="off" placeholder="'+
      (s.triggers.length?"alias":"trigger")+'" aria-label="Add a trigger">'+
    (e?'<span class="chiperr" role="alert">'+esc(e)+'</span>':"")+'</div>';
}
function moves(s){
  const filtered=!!S.filter.trim(),i=S.cfg.snippets.indexOf(s),n=S.cfg.snippets.length;
  const t=filtered?' title="Clear the filter to reorder"':"";
  return '<button class="ib" data-act="move" data-k="'+s._k+'" data-d="-1" aria-label="Move earlier"'+(filtered||i<=0?" disabled":"")+(t||' title="Move earlier"')+'>&#x2191;</button>'+
    '<button class="ib" data-act="move" data-k="'+s._k+'" data-d="1" aria-label="Move later"'+(filtered||i>=n-1?" disabled":"")+(t||' title="Move later"')+'>&#x2193;</button>'+
    '<button class="ib del" data-act="del" data-k="'+s._k+'" aria-label="Delete" title="Delete this snippet">&#x2715;</button>';
}
function listHead(){
  const n=S.cfg.snippets.length,m=shown().length;
  return '<div class="lh"><input class="in flt" data-fk="flt" data-in="filter" type="search" spellcheck="false" autocomplete="off" placeholder="Filter triggers and text" aria-label="Filter snippets" value="'+
    esc(S.filter)+'"><span class="dim">'+(m===n?n+(n===1?" snippet":" snippets"):m+" of "+n)+
    '</span><button class="acc" data-act="add">Add snippet</button></div>';
}
function settingRows(){
  const s=S.cfg.settings;
  const sw=(key,label)=>'<button class="sw'+(s[key]?" on":"")+'" role="switch" aria-checked="'+(!!s[key])+'" aria-label="'+label+
    '" data-fk="sw-'+key+'" data-act="set" data-key="'+key+'" data-val="'+(!s[key])+'"><i></i><span>'+(s[key]?"on":"off")+'</span></button>';
  const seg=(key,opts)=>'<div class="seg">'+opts.map(([v,l])=>'<button class="'+(s[key]===v?"on":"")+
    '" data-act="set" data-key="'+key+'" data-val="'+esc(v)+'">'+l+'</button>').join("")+'</div>';
  const txt=(key,w,label)=>'<input class="in" style="width:'+w+'" data-fk="set-'+key+'" data-in="settext" data-key="'+key+'" spellcheck="false" autocomplete="off" aria-label="'+label+
    '" value="'+esc(s[key])+'">';
  return [
    {l:"Snippets",c:sw("enabled","Snippets on"),
     h:s.enabled?"Listening to what you type.":"Off: nothing expands until this is back on."},
    {l:"Expand",c:seg("expand",[["instant","instant"],["space","on space"]]),
     h:s.expand==="instant"?"Instant: the text appears as soon as the trigger is typed."
                           :"On space: the text appears after the trigger and a space."},
    {l:"Wait for a longer trigger",
     c:'<input class="in" style="width:76px" type="number" min="0" max="2000" step="50" data-fk="set-wait" data-in="setnum" data-key="prefix_wait_ms" aria-label="Wait in milliseconds" value="'+
       esc(s.prefix_wait_ms)+'"><span class="unit">ms</span>',
     h:"When one trigger starts another (.ad and .addr), how long it waits for the rest."},
    {l:"Guess typos",c:sw("autocorrect","Guess typos"),
     h:"A trigger one key off still expands, after a space."},
    {l:"Backspace undoes",c:sw("undo_backspace","Backspace undoes"),
     h:"Backspace right after an expansion brings back what you typed."},
    {l:"Completion shortcut",
     c:'<input class="in rec" style="width:132px" data-fk="set-sc" readonly aria-label="Completion shortcut, press keys to change" value="'+
       esc(s.complete_shortcut)+'" title="Click, then press the keys">',
     h:"Type the start of a text, press it, get the rest. Press again for the next match. Click the field and press keys to change it."},
    {l:"Prefix",c:txt("prefix","52px","Prefix"),
     h:"What your triggers start with. Typo guessing only looks at words that start with it."},
    {l:"Open the list",c:txt("help_trigger","104px","Help trigger"),
     h:"Typing this anywhere opens the list of snippets."},
    {l:"Line break",c:seg("newline",[["shift+enter","shift+enter"],["enter","enter"]]),
     h:"How a line break inside a text is typed when it cannot be pasted. Shift+Enter keeps a chat box from sending."},
    {l:"Leave alone",c:"",
     w:'<textarea class="in skipl" rows="'+Math.min(14,Math.max(3,(s.skip_apps||[]).length+1))+'" data-fk="set-skip" data-in="setlist" data-key="skip_apps" spellcheck="false" autocomplete="off" aria-label="Programs to leave alone, one per line">'+
       esc((s.skip_apps||[]).join("\n"))+'</textarea>',
     h:"Snippets does nothing in these programs (remote control, virtual machines: their keys go to another computer). One program file name per line."},
  ].concat(S.view&&S.view.platform==="linux"?[
    {l:"Hold the keyboard",c:sw("grab_keyboard","Hold the keyboard"),
     h:s.grab_keyboard?"On: the keys Snippets uses (Ctrl+Space, the list's keys) never reach the program you type in."
                      :"Off: every key reaches the program first. Snippets still writes, but Ctrl+Space also goes to the program, Enter never writes a snippet, and the list is for the mouse."},
    {l:"Always Ctrl+Shift+V",c:sw("always_shift_paste","Always paste with Ctrl+Shift+V"),
     h:s.always_shift_paste?"On: Snippets pastes with Ctrl+Shift+V in every program (some programs do not paste with it)."
                           :"Off: Ctrl+Shift+V only in the programs listed below, Ctrl+V elsewhere. Turn on if a terminal gets ^V and the desktop cannot say which program is in front."},
    {l:"Keyboard layout",c:txt("keyboard_layout","150px","Keyboard layout"),
     h:"Empty: the desktop's own"+(S.view.layout_found?" (now "+esc(S.view.layout_found)+")":"")+
       ". If typed keys come out wrong, name the layout here: fr, de(nodeadkeys), us(intl)."},
    {l:"Paste with Ctrl+Shift+V",c:"",
     w:'<textarea class="in skipl" rows="'+Math.min(14,Math.max(3,(s.shift_paste_apps||[]).length+1))+'" data-fk="set-shiftpaste" data-in="setlist" data-key="shift_paste_apps" spellcheck="false" autocomplete="off" aria-label="Programs that paste with Ctrl+Shift+V, one per line">'+
       esc((s.shift_paste_apps||[]).join("\n"))+'</textarea>',
     h:"Terminals paste with Ctrl+Shift+V: Snippets does too in these programs (program or window class names, one per line), where the desktop says which program is in front."},
  ]:[]);
}
// What typing the help word opens, as Snippets itself draws it.
function listShot(){
  const rev=(S.view.revision||"").slice(0,12);
  return '<h3 class="h h2">The list</h3><p class="popn">What typing '+esc(S.cfg.settings.help_trigger||"")+
    ' opens. Drag the line between its two sides to resize them.</p>'+
    '<img class="popimg" alt="The list of snippets, as Snippets draws it" src="api/list.png?q=&amp;r='+esc(rev)+'">';
}
function tryBox(){
  return '<div class="try"><label for="tryin">Try it</label><input id="tryin" class="in" data-fk="try" data-in="try" spellcheck="false" autocomplete="off" autocapitalize="off" placeholder="a trigger, a typo, or the start of a text" value="'+
    esc(S.tryText)+'"><div class="tryres" id="tryres" aria-live="polite">'+tryWords()+'</div></div>';
}
function tryWords(){
  if(!S.tryText)return '<span class="dim">Shows what Snippets would do with what you type here.</span>';
  const r=S.tryRes;
  if(!r)return '<span class="dim">...</span>';
  if(r.ok===false)return '<span class="dim">'+esc(r.error||"No answer.")+'</span>';
  const by=id=>S.cfg.snippets.find(x=>x.id===id);
  const nm=id=>{const s=by(id);return '<b>'+esc(s&&s.triggers[0]||id)+'</b>';};
  const e=r.expand||{},o=[];
  if(e.how==="exact")o.push("Writes the text of "+nm(e.id)+": <q>"+esc((by(e.id)||{}).text||"")+"</q>.");
  else if(e.how==="autocorrect")o.push("After a space it guesses "+nm(e.id)+" and writes its text.");
  else if(e.how==="ambiguous"){const c=e.candidates||[];
    o.push((c.length===2?"Two":c.length)+" possible ("+c.map(nm).join(", ")+"): it opens the list.");}
  else o.push("Nothing expands.");
  const c=r.complete||[],sc='<kbd>'+esc(S.cfg.settings.complete_shortcut||"")+'</kbd>';
  if(c.length===1)o.push(sc+" completes it to "+nm(c[0])+".");
  else if(c.length>1)o.push(sc+" would cycle "+c.map(nm).join(", ")+".");
  return o.join(" ")+(dirty()?' <span class="dim">Tested on the saved version.</span>':"");
}

// ── the ledger: one dense table, settings in a column on the right ──
// The line between the triggers and their text can be dragged. The width lives in a CSS
// variable on the table, so dragging moves every row at once without a repaint (a repaint
// would drop the pointer). Snippets remembers it for next time.
function colW(){const w=+(S.ui&&S.ui.trigger_col);return w>=120&&w<=640?Math.round(w):240;}
function ledger(){
  const rows=shown(),st=S.view.stats||{};
  let h='<div class="grid"><div class="main">'+tryBox()+listHead()+
    '<div class="led" id="led" style="--c1:'+colW()+'px"><div class="ledh"><span>Trigger</span><span>Text</span><span class="r">Uses</span><span></span></div>'+
    '<div class="split" role="separator" aria-orientation="vertical" aria-label="Width of the trigger column" tabindex="0" title="Drag to resize. Double-click to reset."></div>';
  h+=rows.map(s=>{const u=use(s);
    return '<div class="ledr"><div class="c1">'+chips(s)+'</div><div class="c2">'+
      '<textarea class="ta" data-fk="t'+s._k+'" data-in="text" data-k="'+s._k+'" rows="1" spellcheck="false" placeholder="The text it writes" aria-label="Text">'+esc(s.text)+'</textarea>'+
      '<input class="in note'+(s.note?" has":"")+'" data-fk="n'+s._k+'" data-in="note" data-k="'+s._k+'" spellcheck="false" autocomplete="off" placeholder="note" aria-label="Note" value="'+esc(s.note)+'">'+
      '</div><div class="c3"><b class="n">'+u.n+'</b><span class="dim">'+esc(ago(u.last)||"never")+
      '</span></div><div class="c4">'+moves(s)+'</div></div>';}).join("");
  if(!rows.length)h+='<p class="empty">'+(S.cfg.snippets.length?"Nothing matches the filter.":"No snippet yet. Add the first one.")+'</p>';
  const total=+st.total||0;
  h+='</div><p class="totals">'+(total?"Snippets has written "+total+(total===1?" text":" texts")+" for you so far.":"Nothing written yet.")+'</p></div>'+
    '<aside class="aside"><h3 class="h">Behaviour</h3>'+
    settingRows().map(r=>'<div class="sr"><div class="srl"><span>'+r.l+'</span><span class="ctl">'+r.c+'</span></div>'+(r.w||"")+'<p>'+r.h+'</p></div>').join("")+
    listShot()+'</aside></div>';
  return h;
}

// ── edits ──
function add(){
  const s={id:"",triggers:[],text:"",note:"",_k:++S.k};
  S.cfg.snippets.push(s);S.filter="";S.chipErr=null;
  paint();focusField("c"+s._k);
  const el=document.querySelector('#app [data-fk="c'+s._k+'"]');if(el)el.scrollIntoView({block:"center"});
}
function del(k){const a=S.cfg.snippets,i=a.findIndex(s=>s._k===k);if(i<0)return;a.splice(i,1);paint();}
function move(k,d){
  const a=S.cfg.snippets,i=a.findIndex(s=>s._k===k),j=i+d;
  if(i<0||j<0||j>=a.length)return;
  [a[i],a[j]]=[a[j],a[i]];paint();
}
// Triggers. A chip change redraws only its own chip box, so a click already on its way to
// another button still lands on that button.
function chipsPaint(k){
  const s=snip(k);if(!s)return;
  const had=document.activeElement&&document.activeElement.dataset&&document.activeElement.dataset.fk==="c"+k;
  S.painting=true;
  try{document.querySelectorAll('#app [data-chips="'+k+'"]').forEach(el=>{el.outerHTML=chips(s);});}
  finally{S.painting=false;}
  if(had)focusField("c"+k);
  barPaint();
}
function trigAdd(k,raw){
  const s=snip(k),t=String(raw||"").trim();
  if(!s||!t)return true;
  const low=t.toLowerCase();let msg="";
  if(/\s/.test(t))msg="A trigger cannot hold a space.";
  else if([...t].length<2)msg="Two characters or more.";
  else if(low===String(S.cfg.settings.help_trigger||"").toLowerCase())msg=t+" opens the list. Pick another.";
  else{const o=S.cfg.snippets.find(x=>x.triggers.some(y=>y.toLowerCase()===low));
    if(o)msg=o===s?t+" is already here.":t+" already belongs to "+(o.triggers[0]||"another snippet")+".";}
  if(msg){S.chipErr={k,msg};return false;}
  s.triggers.push(t);S.chipErr=null;return true;
}
function chipKey(e,k){
  const el=e.target;
  if(e.key==="Enter"||e.key===","||e.key===" "){
    e.preventDefault();
    if(!el.value.trim())return;
    const ok=trigAdd(k,el.value),keep=ok?"":el.value;
    chipsPaint(k);
    const n=document.querySelector('#app [data-fk="c'+k+'"]');if(n){n.value=keep;n.focus();}
  }else if(e.key==="Backspace"&&!el.value){
    const s=snip(k);if(s&&s.triggers.length){e.preventDefault();s.triggers.pop();S.chipErr=null;chipsPaint(k);focusField("c"+k);}
  }else if(S.chipErr&&S.chipErr.k===k&&e.key.length===1){
    S.chipErr=null;const m=el.parentNode.querySelector(".chiperr");if(m)m.remove();
  }
}
function chipBlur(el,k){
  if(S.painting||!el.isConnected||!el.value.trim())return;
  const v=el.value,ok=trigAdd(k,v);
  chipsPaint(k);
  if(!ok){const n=document.querySelector('#app [data-fk="c'+k+'"]');if(n)n.value=v;}
}
function setVal(key,val){S.cfg.settings[key]=val;paint();}
function record(e){
  if(e.key==="Tab"&&!e.ctrlKey&&!e.altKey&&!e.metaKey)return;      // Tab alone still leaves the field
  e.preventDefault();
  if(["Control","Shift","Alt","Meta","AltGraph"].includes(e.key))return;
  if(e.key==="Escape"){e.target.blur();return;}
  let key="";
  if(/^Digit[0-9]$/.test(e.code))key=e.code.slice(5);
  else if(/^F([1-9]|1[0-9]|2[0-4])$/.test(e.key))key=e.key.toLowerCase();
  else if(e.key===" ")key="space";
  else if(e.key==="Tab")key="tab";
  else if(e.key==="Enter")key="enter";
  else if(/^[a-zA-Z]$/.test(e.key))key=e.key.toLowerCase();
  if(!key){toast("Completion shortcut","Use a letter, a digit, Space, Tab, Enter or F1 to F24.","bad");return;}
  const mods=(e.ctrlKey?"ctrl+":"")+(e.altKey?"alt+":"")+(e.shiftKey?"shift+":"")+(e.metaKey?"win+":"");
  if(!mods&&!/^f\d+$/.test(key)){toast("Completion shortcut","Hold Ctrl, Alt or Win with it.","bad");return;}
  if(mods==="shift+"&&!/^f\d+$/.test(key)){toast("Completion shortcut","Shift alone would take ordinary typing. Add Ctrl, Alt or Win.","bad");return;}
  S.cfg.settings.complete_shortcut=mods+key;e.target.value=mods+key;barPaint();
}
// Try it: asked of Snippets itself, 200 ms after the last key.
function tryIt(v){
  S.tryText=v;clearTimeout(S.tryT);
  if(!v){S.tryRes=null;tryPaint();return;}
  S.tryT=setTimeout(tryAsk,200);
}
async function tryAsk(){
  const seq=++S.trySeq,typed=S.tryText;
  if(!typed)return;
  let j;
  try{j=await get("api/resolve?typed="+encodeURIComponent(typed));}
  catch(e){j={ok:false,error:String(e&&e.message||e)};paint();}
  if(seq!==S.trySeq)return;
  S.tryRes=j;tryPaint();
}
function tryPaint(){const el=$("#tryres");if(el)el.innerHTML=tryWords();}

// ── save, undo, redo, start ──
async function act(verb,body,okTitle,okText){
  if(S.busy)return false;
  S.busy=true;barPaint();
  const {ok,j}=await post("api/"+verb,body);
  S.busy=false;
  if(ok){take(j);S.ui=j.ui||S.ui;paint();toast(okTitle,okText,"ok");if(S.tryText)tryAsk();return true;}
  S.err=verb==="save"?j:null;
  paint();
  toast(verb==="save"?"Not saved":"Not done",j.error||"failed","bad");
  return false;
}
function save(){
  if(!dirty())return;
  const a=document.activeElement;
  if(a&&a.classList&&a.classList.contains("chipin")&&a.value.trim())a.blur();   // a typed trigger counts
  return act("save",{config:out(),revision:S.view.revision},"Saved","Snippets reads the new version within two seconds.");
}
function undo(){if(!dirty())return act("undo",{},"Undone","Back to the version before the last save. Redo brings it forward again.");}
function redo(){if(!dirty())return act("redo",{},"Redone","Forward to the version you undid.");}
function discard(){if(!dirty())return;take(S.view);paint();toast("Discarded","Back to the saved version.");}
async function reload(){S.view=null;S.err=null;await load();}
async function start(){
  if(S.busy)return;
  S.busy=true;barPaint();
  const {ok,j}=await post("api/start",{});
  S.busy=false;
  if(j&&j.state&&S.view)S.view.state=j.state;
  paint();
  if(ok)toast("Snippets","Started.","ok");else toast("Snippets",j.error||"failed","bad");
}
// The divider between the triggers and their text.
function splitMax(){const led=$("#led");return Math.max(160,Math.min(640,(led?led.clientWidth:900)-340));}
function splitSet(w,keep){
  w=Math.round(Math.max(120,Math.min(splitMax(),w)));
  const led=$("#led");if(!led)return;
  led.style.setProperty("--c1",w+"px");
  led.querySelectorAll("textarea.ta").forEach(grow);       // the text column changed width
  S.ui.trigger_col=w;
  if(keep)splitSave();
}
async function splitSave(){
  const {ok}=await post("api/ui",{trigger_col:S.ui.trigger_col});
  if(!ok)toast("Column width","Not remembered.","bad");
}

// ── the listeners ──
const num=(el,name)=>parseInt(el.dataset[name],10);
document.addEventListener("click",e=>{
  const b=e.target.closest("[data-act]");
  if(!b){const c=e.target.closest(".chips");if(c&&e.target===c)focusField("c"+c.dataset.chips);return;}
  if(b.disabled)return;
  const k=num(b,"k");
  switch(b.dataset.act){
    case "save":save();break;
    case "undo":undo();break;
    case "redo":redo();break;
    case "discard":discard();break;
    case "reload":reload();break;
    case "start":start();break;
    case "add":add();break;
    case "del":del(k);break;
    case "move":move(k,num(b,"d"));break;
    case "trigdel":{const s=snip(k);if(s){s.triggers.splice(num(b,"i"),1);S.chipErr=null;chipsPaint(k);}break;}
    case "set":{const v=b.dataset.val;setVal(b.dataset.key,v==="true"?true:v==="false"?false:v);break;}
  }
});
document.addEventListener("input",e=>{
  const el=e.target,kind=el.dataset&&el.dataset.in;if(!kind)return;
  const s=el.dataset.k?snip(num(el,"k")):null;
  switch(kind){
    case "text":if(s){s.text=el.value;grow(el);barPaint();}break;
    case "note":if(s){s.note=el.value;el.classList.toggle("has",!!s.note);barPaint();}break;
    case "filter":S.filter=el.value;paint();break;
    case "try":tryIt(el.value);break;
    case "settext":S.cfg.settings[el.dataset.key]=el.value;barPaint();break;
    case "setlist":S.cfg.settings[el.dataset.key]=el.value.split(/\r?\n/).map(x=>x.trim()).filter(Boolean);barPaint();break;
    case "setnum":{const n=parseInt(el.value,10);S.cfg.settings[el.dataset.key]=isNaN(n)?0:n;barPaint();break;}
  }
});
document.addEventListener("keydown",e=>{
  const el=e.target;
  if(el.classList){
    if(el.classList.contains("rec"))return record(e);
    if(el.classList.contains("chipin"))chipKey(e,num(el,"k"));
    if(el.classList.contains("split")&&(e.key==="ArrowLeft"||e.key==="ArrowRight")){
      e.preventDefault();splitSet(colW()+(e.key==="ArrowRight"?16:-16),true);return;}
  }
  if((e.ctrlKey||e.metaKey)&&!e.altKey&&!e.shiftKey&&e.key.toLowerCase()==="s"){e.preventDefault();save();}
});
document.addEventListener("focusout",e=>{
  const el=e.target;
  if(el.classList&&el.classList.contains("chipin"))chipBlur(el,num(el,"k"));
});
document.addEventListener("pointerdown",e=>{
  const el=e.target.closest(".split");if(!el||(e.button!==undefined&&e.button!==0))return;
  e.preventDefault();
  S.drag={x:e.clientX,w:colW(),el,id:e.pointerId};
  el.setPointerCapture(e.pointerId);el.classList.add("on");
});
document.addEventListener("pointermove",e=>{if(S.drag)splitSet(S.drag.w+e.clientX-S.drag.x,false);});
const dragEnd=()=>{
  if(!S.drag)return;
  const d=S.drag;S.drag=null;d.el.classList.remove("on");
  try{d.el.releasePointerCapture(d.id);}catch(x){}
  splitSave();
};
document.addEventListener("pointerup",dragEnd);
document.addEventListener("pointercancel",dragEnd);
document.addEventListener("dblclick",e=>{if(e.target.closest(".split"))splitSet(240,true);});
// Back on the page: read the file again, so a hand edit shows (edits in hand are kept).
document.addEventListener("visibilitychange",()=>{if(document.visibilityState==="visible"&&!S.busy)load();});
window.addEventListener("beforeunload",e=>{if(dirty()){e.preventDefault();e.returnValue="";}});
load();
})();
