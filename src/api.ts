import {pcmLevel} from './audio-level';
import {OperationMailbox, type OperationSnapshot} from './operation-recovery';
import { getVersion } from '@tauri-apps/api/app';
import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { openUrl } from '@tauri-apps/plugin-opener';
import { open, save } from '@tauri-apps/plugin-dialog';
import {tr, currentLanguage, type LanguagePreference} from './i18n';

export type RecognitionConfig = {provider:'local'|'openrouter';model:string;mode:'local'|'streaming'|'transcription'};
export type PostprocessRule = {id:string;name:string;instruction:string};
export type TextModel = {id:string;name:string;contextLength:number;maxCompletionTokens:number|null};
export type PostprocessResult = {id:string;ruleId:string;ruleName:string;instruction:string;model:string;createdAt:number;text:string};

export type Entry = {
  id: string; name: string; inputPath: string; outputPath: string | null;
  configuration?: RecognitionConfig | null; model: string | null; createdAt: number; sizeBytes?: number | null; durationSeconds?: number | null; results?:PostprocessResult[];
  /** Passages `[fromSeconds,toSeconds]` the model could not transcribe in full. */
  incompleteRanges?:[number,number][];
};
export type Progress = { kind: 'download' | 'transcribe' | 'postprocess' | 'import' | 'storage' | 'update'; stage: string; current: number; total: number; elapsed: number; recordId?: string | null };
/** `transcription-queue` event: the step a record reached in the transcription queue. */
export type QueueEvent = { recordId: string; state: 'queued' | 'running' | 'finished' | 'failed' | 'cancelled'; error?: string | null };
/** A record in the native transcription queue, in running order. */
export type QueueItem = { recordId: string; state: 'queued' | 'running' };
export type Settings = {language:LanguagePreference;systemLanguage:'ru'|'en';openrouterUrl:string;hasToken:boolean;storageParent:string;storagePath:string;lastConfiguration:RecognitionConfig;chunkSeconds?:number};
export type CloudModel = {id:string;name:string;modes:('streaming'|'transcription')[];preferredMode:'streaming'|'transcription'};
export type RuntimePlatform = 'android'|'macos'|'linux'|'windows'|'ios'|'unknown';
export type RuntimeCapabilities={os:RuntimePlatform;mobile:boolean;localRecognition:boolean;customStorage:boolean;nativeAudio:boolean;audioRecording:boolean};
export type AudioSelection={path:string;name?:string|null};
export type AndroidRelease = {version:string;url:string;notes?:string;pub_date?:string;sha256?:string};
export const preview = import.meta.env.DEV && !('__TAURI_INTERNALS__' in window);
export const previewPlatform:RuntimePlatform = preview&&new URLSearchParams(window.location.search).get('platform')==='android'?'android':'macos';
export const previewCapabilities:RuntimeCapabilities={os:previewPlatform,mobile:previewPlatform==='android',localRecognition:previewPlatform!=='android',customStorage:previewPlatform!=='android',nativeAudio:true,audioRecording:true};
let nativePlatform:RuntimeCapabilities|null=preview?previewCapabilities:null;
export async function loadRuntimePlatform():Promise<RuntimeCapabilities> {nativePlatform=await call<RuntimeCapabilities>('get_runtime_platform');return nativePlatform;}
const previewListeners = new Map<string, Set<(payload: unknown) => void>>();
const previewFiles = new Map<string, { file: File; url: string }>();
const previewTexts = new Map<string, string>();
const installedModels = new Set(['whisper-base']);
let previewEntries: Entry[] = [];
let previewRules:PostprocessRule[]=[];
let previewPlayer:HTMLAudioElement|null=null;
let previewFailed=false;
function previewPlayerState():NativePlayerState{return {duration:previewPlayer&&Number.isFinite(previewPlayer.duration)?previewPlayer.duration:0,currentTime:previewPlayer?.currentTime||0,playing:Boolean(previewPlayer&&!previewPlayer.paused&&!previewPlayer.ended)};}
if(preview){try{const rules=JSON.parse(localStorage.getItem('hearfolio-preview-rules')||'[]');if(Array.isArray(rules))previewRules=rules;}catch{/* Ignore malformed preview rules. */}}
let previewSettings:Settings={language:'system',systemLanguage:currentLanguage(),openrouterUrl:'https://openrouter.ai/api/v1',chunkSeconds:120,hasToken:false,storageParent:'/Users/you',storagePath:'/Users/you/.hearfolio',lastConfiguration:{provider:'local',model:'whisper-base',mode:'local'}};
if(previewPlatform==='android')previewSettings={...previewSettings,storageParent:'',storagePath:'/data/user/0/app.hearfolio/files/.hearfolio',lastConfiguration:{provider:'openrouter',model:'google/gemini-2.5-flash',mode:'streaming'}};
if (preview) {
  try {
    const saved = JSON.parse(localStorage.getItem('hearfolio-preview-settings') || 'null');
    if (saved) previewSettings = {...previewSettings, ...saved};
    if(previewPlatform==='android'){previewSettings.storageParent='';previewSettings.storagePath='/data/user/0/app.hearfolio/files/.hearfolio';}
    if(previewPlatform==='android'&&previewSettings.lastConfiguration.provider==='local')previewSettings.lastConfiguration={provider:'openrouter',model:'google/gemini-2.5-flash',mode:'streaming'};
  } catch { /* Ignore malformed development preview preferences. */ }
}
function emit(name: string, payload: unknown) { previewListeners.get(name)?.forEach(callback => callback(payload)); }
const delay = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

const operationMailbox = new OperationMailbox();
const handledOperationKey='hearfolio-handled-operations';
const handledOperations=new Set<string>();
try { for(const id of JSON.parse(localStorage.getItem(handledOperationKey)||'[]')) if(typeof id==='string')handledOperations.add(id); } catch { /* Ignore malformed UI receipts. */ }
export function operationHandled(id:string) { return handledOperations.has(id); }
export function markOperationHandled(id:string) {
  handledOperations.add(id);
  while(handledOperations.size>50)handledOperations.delete(handledOperations.values().next().value!);
  try {localStorage.setItem(handledOperationKey,JSON.stringify([...handledOperations]));} catch { /* Native result stays available even without a UI receipt. */ }
  // Durable receipt in Rust: an acknowledged snapshot reads as idle, so cleared
  // WebView storage cannot replay it. Other receipts (e.g. `recording:<id>`) are UI-only.
  if(!preview&&!id.includes(':'))void invoke('acknowledge_operation',{id}).catch(()=>{});
}
export function observePendingOperation(snapshot:OperationSnapshot) {
  const result=operationMailbox.observe(snapshot);
  if(result.terminal&&snapshot.id)markOperationHandled(snapshot.id);
  return result;
}
/** Payload of the `partial-text` event: the full text so far, not a delta. */
export type PartialTextEvent={text:string;recordId:string|null;operationId:string|null};
/** Result of `cloud_resume_state`: committed cloud chunks of an unfinished attempt. */
export type CloudResume={done:number;total:number;configuration:RecognitionConfig};
async function invokeOperation<T>(command:string,args:Record<string,unknown>):Promise<T> {
  const kind=command==='apply_postprocess'?'postprocess':command==='import_audio'?'import':null;
  if(nativePlatform?.os!=='android'||!kind)return invoke<T>(command,args);
  const readSnapshot=()=>invoke<OperationSnapshot>('operation_activity_snapshot').catch(()=>null);
  const before=await readSnapshot();
  return new Promise<T>((resolve,reject)=>{
    const recordId=kind==='import'?null:String(args.id||'');
    const request:Parameters<OperationMailbox['begin']>[0]={kind,recordId,excludedId:before?.id||'',resolve:value=>resolve(value as T),reject};
    const release=operationMailbox.begin(request);
    const finish=async(value:T|undefined,error?:unknown)=>{
      const snapshot=await readSnapshot();
      if(snapshot?.id&&snapshot.id!==before?.id&&(!request.id||request.id===snapshot.id)&&snapshot.kind===kind&&snapshot.state!=='running'&&snapshot.state!=='idle'&&(recordId===null||snapshot.recordId===recordId))markOperationHandled(snapshot.id);
      release();if(error!==undefined)reject(error);else resolve(value as T);
    };
    invoke<T>(command,args).then(value=>void finish(value),error=>void finish(undefined,error));
  });
}

// Captured audio that never made it into the archive (failed or interrupted import).
export type LooseRecording = {id?:string;path:string;sizeBytes:number;createdAt:number;durationSeconds?:number|null};
let previewLoose:LooseRecording[]=new URLSearchParams(window.location.search).get('loose')==='1'?[{path:'/preview/temp/hearfolio-recording-1.wav',sizeBytes:362_000_000,createdAt:Date.now()-3*3600_000,durationSeconds:3780}]:[];
export const listLooseRecordings=()=>call<LooseRecording[]>('list_loose_recordings');
export const adoptLooseRecording=(path:string)=>call<void>('adopt_loose_recording',{path});
export const exportLooseRecording=(path:string,name:string,share:boolean)=>call<void>('export_loose_recording',{path,name,share});
// The preview queue mirrors the native one: records are transcribed one at a time, in order.
let previewCancelled='';
const previewQueue:{id:string;configuration?:RecognitionConfig;running:boolean}[]=[];
let previewQueueRunning=false;
async function previewTranscribe(id:string,configurationArgument?:RecognitionConfig):Promise<string> {
      const entry = previewEntries.find(entry => entry.id === id);
      if (!entry) throw new Error('errors.record_not_found');
      const configuration={...(configurationArgument || entry.configuration || previewSettings.lastConfiguration)};
      entry.configuration=configuration;
      const result = currentLanguage()==='en'?'Today we discussed our plans for next week. We will start by updating the interface to make recordings easy to work with.\n\nThe transcript keeps all our decisions together so we can revisit them later. We will assign tasks after the meeting and review the results on Friday.':'Сегодня мы обсудили планы на следующую неделю. Начнём с обновления интерфейса: важно сделать работу с записями простой и понятной.\n\nВсе договорённости сохраняются в расшифровке, чтобы к ним можно было вернуться позже. Задачи распределим после встречи, а в пятницу проверим результат.';
      // Like a real cloud run: whole segments arrive every few seconds.
      const segments=result.match(/[^.!?]+[.!?]+\s*/g)||[result],started=Date.now();
      for (let index = 0; index < segments.length; index++) {
        emit('task-progress', {kind:'transcribe',recordId:entry.id,stage:'progress.sendCloudChunk',current:index,total:segments.length,elapsed:Math.floor((Date.now()-started)/1000)});
        await delay(2200+Math.random()*1200);if(previewCancelled===id){previewCancelled='';throw new Error('errors.operationCancelled');}
        if(index===0){previewSettings.lastConfiguration=configuration;localStorage.setItem('hearfolio-preview-settings',JSON.stringify(previewSettings));}
        emit('partial-text', {text:segments.slice(0,index+1).join(''),recordId:entry.id,operationId:null} satisfies PartialTextEvent);
        emit('task-progress', {kind:'transcribe',recordId:entry.id,stage:'progress.recognizedChunks',current:index+1,total:segments.length,elapsed:Math.floor((Date.now()-started)/1000)});
        // `?fail=transcribe` ends the first attempt after two segments, to exercise the error and retry states.
        if(index===1&&!previewFailed&&new URLSearchParams(window.location.search).get('fail')==='transcribe'){previewFailed=true;throw new Error('errors.cloudHttp|HTTP 503: preview outage');}
      }
      previewTexts.set(entry.id,result); entry.outputPath='preview.txt'; entry.model=configuration.model; return result;
}
async function runPreviewQueue() {
  if(previewQueueRunning)return;previewQueueRunning=true;
  try{
    while(previewQueue.length){
      const item=previewQueue[0];item.running=true;emit('transcription-queue',{recordId:item.id,state:'running',error:null});
      try{await previewTranscribe(item.id,item.configuration);previewQueue.shift();emit('transcription-queue',{recordId:item.id,state:'finished',error:null});}
      catch(error){previewQueue.shift();const message=error instanceof Error?error.message:String(error);emit('transcription-queue',{recordId:item.id,state:message==='errors.operationCancelled'?'cancelled':'failed',error:message});}
    }
  }finally{previewQueueRunning=false;}
}
const previewQueueSnapshot=()=>previewQueue.map(item=>({recordId:item.id,state:item.running?'running':'queued'}));
export async function call<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!preview) return invokeOperation<T>(command, args);
  let value: unknown;
  switch (command) {
    case 'recording_activity_snapshot':case 'operation_activity_snapshot':value={state:'idle'};break;
    case 'acknowledge_operation':case 'cancel_background_operation':value=undefined;break;
    case 'cloud_resume_state':value=null;break;
    case 'unfinished_transcriptions':value=new URLSearchParams(window.location.search).get('unfinished')==='1'&&previewEntries[0]&&!previewEntries[0].outputPath?[{id:previewEntries[0].id,done:3,total:8}]:[];break;
    case 'import_quick_recordings':value=[];break;
    case 'list_loose_recordings':value=previewLoose.map(item=>({...item}));break;
    case 'adopt_loose_recording':case 'export_loose_recording':if(!previewLoose.some(item=>item.path===args.path))throw new Error('errors.recordMissing');break;
    case 'get_runtime_platform':value={...previewCapabilities};break;
    case 'get_latest_android_release':value=new URLSearchParams(window.location.search).get('update')==='available'?{version:'0.2.0',url:'https://github.com/bubaley/hearfolio/releases/latest'}:null;break;
    case 'runtime_status': value = {ffmpeg:true,whisper:true,nemo:false}; break;
    case 'model_status': value = ['whisper-tiny','whisper-base','whisper-small','nemotron-3.5'].map(id => ({id,installed:installedModels.has(id)})); break;
    case 'list_history': value = previewEntries.map(entry => ({...entry})); break;
    case 'prepare_native_playback': {
      const entry=previewEntries.find(item=>item.id===args.id),selected=entry&&previewFiles.get(entry.inputPath);
      if(!selected)throw new Error('errors.audioRead');previewPlayer?.pause();
      const player=new Audio(selected.url);previewPlayer=player;player.preload='metadata';
      await new Promise<void>((resolve,reject)=>{const timeout=setTimeout(()=>reject(new Error('errors.audioPlayback')),5000);player.onloadedmetadata=()=>{clearTimeout(timeout);resolve();};player.onerror=()=>{clearTimeout(timeout);reject(new Error('errors.audioPlayback'));};player.load();});
      entry!.durationSeconds=player.duration;value=previewPlayerState();break;
    }
    case 'native_playback_state':value=previewPlayerState();break;
    case 'play_native_playback':if(!previewPlayer)throw new Error('errors.audioPlayback');await previewPlayer.play();break;
    case 'pause_native_playback':previewPlayer?.pause();break;
    case 'seek_native_playback':if(previewPlayer)previewPlayer.currentTime=Math.max(0,Math.min(Number(args.seconds),previewPlayer.duration||0));break;
    case 'release_native_playback':previewPlayer?.pause();previewPlayer=null;break;
    case 'list_postprocess_rules': value=previewRules.map(rule=>({...rule}));break;
    case 'save_postprocess_rule': {
      const input=args.rule as PostprocessRule;
      const rule={id:input.id||crypto.randomUUID(),name:input.name.trim(),instruction:input.instruction.trim()};
      if(!rule.name||rule.name.length>200)throw new Error('errors.postprocessRuleNameInvalid');
      if(!rule.instruction||rule.instruction.length>8000)throw new Error('errors.postprocessInstructionInvalid');
      previewRules=[...previewRules.filter(item=>item.id!==rule.id),rule];
      localStorage.setItem('hearfolio-preview-rules',JSON.stringify(previewRules));value={...rule};break;
    }
    case 'delete_postprocess_rule': previewRules=previewRules.filter(rule=>rule.id!==args.id);localStorage.setItem('hearfolio-preview-rules',JSON.stringify(previewRules));break;
    case 'list_text_models': await delay(250);value=[{id:'google/gemini-2.5-flash',name:'Gemini 2.5 Flash',contextLength:1048576,maxCompletionTokens:65536},{id:'anthropic/claude-sonnet-4',name:'Claude Sonnet 4',contextLength:200000,maxCompletionTokens:64000}];break;
    case 'apply_postprocess': {
      const entry=previewEntries.find(item=>item.id===args.id),rule=previewRules.find(item=>item.id===args.ruleId);
      if(!entry)throw new Error('errors.recordMissing');if(!rule)throw new Error('errors.postprocessRuleMissing');
      if(!previewTexts.get(entry.id))throw new Error('errors.postprocessTranscriptRequired');
      if(!previewSettings.hasToken)throw new Error('errors.tokenRequired');
      const runId=crypto.randomUUID();
      const result=currentLanguage()==='en'?'The team discussed next week’s plans.\n\n• Update the interface to simplify working with recordings.\n• Assign tasks after the meeting.\n• Review the results on Friday.':'Обсудили планы на следующую неделю.\n\n• Обновить интерфейс и упростить работу с записями.\n• Распределить задачи после встречи.\n• Проверить результат в пятницу.';
      for(let current=0;current<result.length;current+=30){emit('task-progress',{kind:'postprocess',stage:'progress.postprocess',current,total:result.length,elapsed:Math.floor(current/60)});emit('postprocess-text',{recordId:entry.id,runId,text:result.slice(0,current)});await delay(100);}
      const saved:PostprocessResult={id:runId,ruleId:rule.id,ruleName:rule.name,instruction:rule.instruction,model:String(args.model),createdAt:Date.now(),text:result};
      entry.results=[...(entry.results||[]),saved];value=saved;break;
    }
    case 'get_settings': value = {...previewSettings}; break;
    case 'save_settings':
      previewSettings = {...previewSettings, ...(args.settings as Partial<Settings>), hasToken: args.token !== undefined ? Boolean(args.token) : previewSettings.hasToken};
      localStorage.setItem('hearfolio-preview-settings', JSON.stringify(previewSettings));
      value = {...previewSettings}; break;
    case 'set_storage_parent':
      for(let current=0;current<=3;current++){emit('task-progress',{kind:'storage',stage:'progress.storage_copy',current,total:3,elapsed:current});await delay(120);}
      previewSettings={...previewSettings,storageParent:String(args.parent),storagePath:String(args.parent).replace(/\/$/,'')+'/.hearfolio'};
      localStorage.setItem('hearfolio-preview-settings',JSON.stringify(previewSettings));value={...previewSettings};break;
    case 'list_openrouter_models':
      await delay(350);
      value=[{id:'google/gemini-2.5-flash',name:'Gemini 2.5 Flash',modes:['streaming'],preferredMode:'streaming'},{id:'google/gemini-2.5-pro',name:'Gemini 2.5 Pro',modes:['streaming'],preferredMode:'streaming'},{id:'fish-audio/transcribe-1-pro',name:'Fish Audio Transcribe 1 Pro',modes:['transcription'],preferredMode:'transcription'}];break;
    case 'update_record_configuration': {
      const entry=previewEntries.find(entry=>entry.id===args.id);if(!entry)throw new Error('errors.record_not_found');
      entry.configuration={...(args.configuration as RecognitionConfig)};value={...entry};break;
    }
    case 'import_audio': {
      const path = String(args.path); const selected = previewFiles.get(path);
      const entry: Entry = {id:crypto.randomUUID(),name:(args.name?String(args.name):'') || selected?.file.name || path.split('/').pop() || 'Recording.m4a',configuration:{...(args.configuration as RecognitionConfig || previewSettings.lastConfiguration)},inputPath:path,outputPath:null,model:null,createdAt:Date.now(),sizeBytes:selected?.file.size};
      previewEntries.unshift(entry); previewLoose=previewLoose.filter(item=>item.path!==path); value = {...entry}; break;
    }
    case 'get_history': {
      const entry = previewEntries.find(entry => entry.id === args.id);
      if (!entry) throw new Error('errors.record_not_found');
      value = {entry:{...entry}, text:previewTexts.get(entry.id) || ''}; break;
    }
    case 'rename_history': {
      const entry = previewEntries.find(entry => entry.id === args.id);
      if (!entry) throw new Error('errors.record_not_found');
      const name=String(args.name).trim();
      if (!name || name.length>200 || /[\u0000-\u001f\u007f]/.test(name)) throw new Error('errors.invalid_record_name');
      entry.name=name; value={...entry}; break;
    }
    case 'delete_history': {
      const entry = previewEntries.find(entry => entry.id === args.id);
      if (entry) releasePreviewFile(entry.inputPath);
      previewEntries = previewEntries.filter(entry => entry.id !== args.id); previewTexts.delete(String(args.id)); break;
    }
    case 'clear_history': previewEntries.forEach(entry => releasePreviewFile(entry.inputPath)); previewEntries=[]; previewTexts.clear(); break;
    case 'download_model':
      for (let current = 0; current <= 100; current += 20) { emit('task-progress', {kind:'download',stage:'progress.download',current:current * 1048576,total:100 * 1048576,elapsed:current / 20}); await delay(200); }
      installedModels.add(String(args.id)); break;
    case 'enqueue_transcription': {
      const id=String(args.id),entry=previewEntries.find(item=>item.id===id);
      if (!entry) throw new Error('errors.recordMissing');
      if (!previewQueue.some(item=>item.id===id)) {previewQueue.push({id,configuration:args.configuration as RecognitionConfig|undefined,running:false});emit('transcription-queue',{recordId:id,state:'queued',error:null});void runPreviewQueue();}
      value=previewQueueSnapshot(); break;
    }
    case 'transcription_queue': value=previewQueueSnapshot(); break;
    case 'cancel_transcription': {
      const at=previewQueue.findIndex(item=>item.id===args.id);
      if (at>=0&&!previewQueue[at].running) {previewQueue.splice(at,1);emit('transcription-queue',{recordId:String(args.id),state:'cancelled',error:'errors.operationCancelled'});}
      else if (at>=0) previewCancelled=String(args.id);
      break;
    }
    default: throw new Error(`Preview command unavailable: ${command}`);
  }
  return value as T;
}
function releasePreviewFile(path: string) { const selected=previewFiles.get(path); if (selected) URL.revokeObjectURL(selected.url); previewFiles.delete(path); }
export function registerPreviewFile(file: File) { const path=`preview:${crypto.randomUUID()}`; previewFiles.set(path,{file,url:URL.createObjectURL(file)}); return path; }

type BrowserRecording={stream:MediaStream;context:AudioContext;source:MediaStreamAudioSourceNode;processor:ScriptProcessorNode;mute:GainNode;queue:Promise<void>;pending:number;error:Error|null;chunks:Int16Array[];level:number;paused:boolean;batch:Int16Array[];batchSamples:number};
// One IPC per ~1 s of PCM instead of per ScriptProcessor buffer (~12/s). Rust caps a body at 65536 samples.
function flushRecordingBatch(recording:BrowserRecording,force=false){
  if(!recording.batchSamples)return;
  const body=new Uint8Array(recording.batchSamples*2);let offset=0;
  for(const part of recording.batch){body.set(new Uint8Array(part.buffer,part.byteOffset,part.byteLength),offset);offset+=part.byteLength;}
  recording.batch=[];recording.batchSamples=0;
  // Bound queued IPC chunks; a stalled disk must never buffer an hour in RAM. The final flush on stop is exempt so no audio is dropped.
  if(!force&&recording.pending>=8){recording.error=new Error('errors.recordingStop');recording.stream.getTracks().forEach(track=>track.stop());return;}
  recording.pending++;
  // Raw little-endian PCM body; Rust decimates to 16 kHz and owns the WAV.
  recording.queue=recording.queue.then(()=>invoke<void>('append_audio_recording',body)).catch(()=>{recording.error=new Error('errors.recordingStop');recording.stream.getTracks().forEach(track=>track.stop());}).finally(()=>{recording.pending--;});
}
let browserRecording:BrowserRecording|null=null;
let browserInputLevel=0;
export function recordingInputLevel(){
  if(fixtureRecording){
    if(fixturePaused)return 0;
    const bucket=Math.floor((fixtureElapsed+performance.now()-fixtureStartedAt)/125);
    const amplitudes=[.004,.008,.03,.09,.16,.07,.022,.045];
    return pcmLevel(Float32Array.from({length:1600},(_,i)=>Math.sin(i*2*Math.PI*440/16000)*amplitudes[bucket%amplitudes.length]));
  }
  return browserRecording&&!browserRecording.error?browserInputLevel:0;
}
let recordingGeneration=0, recordingStarting=false, fixtureRecording=false;
let fixtureStartedAt=0,fixtureElapsed=0,fixturePaused=false;
let nativeRecordingActive=false;
export function restoreNativeRecordingFlag(active:boolean){if(!preview&&nativePlatform?.os==='android')nativeRecordingActive=active;}
function microphoneError(error:unknown):Error {
  if(typeof error==='string'&&error.startsWith('errors.'))return new Error(error);
  if(error instanceof Error&&error.message.startsWith('errors.'))return error;
  const name=error instanceof DOMException?error.name:'';
  return new Error(name==='NotAllowedError'||name==='SecurityError'?'errors.microphonePermissionDenied':name==='NotFoundError'||name==='NotSupportedError'?'errors.recordingUnavailable':'errors.recordingStart');
}
function closeBrowserRecording(recording:BrowserRecording) {
  browserInputLevel=0;
  recording.processor.onaudioprocess=null;recording.processor.disconnect();recording.source.disconnect();recording.mute.disconnect();
  recording.stream.getTracks().forEach(track=>track.stop());void recording.context.close().catch(()=>{});
}
function recordingWav(chunks:Int16Array[],rate:number):File {
  const length=chunks.reduce((sum,chunk)=>sum+chunk.length*2,0),header=new ArrayBuffer(44),view=new DataView(header);
  const text=(offset:number,value:string)=>{for(let index=0;index<value.length;index++)view.setUint8(offset+index,value.charCodeAt(index));};
  text(0,'RIFF');view.setUint32(4,length+36,true);text(8,'WAVE');text(12,'fmt ');view.setUint32(16,16,true);view.setUint16(20,1,true);view.setUint16(22,1,true);view.setUint32(24,rate,true);view.setUint32(28,rate*2,true);view.setUint16(32,2,true);view.setUint16(34,16,true);text(36,'data');view.setUint32(40,length,true);
  return new File([header,...chunks.map(chunk=>new Uint8Array(chunk.buffer) as BlobPart)],`Recording-${Date.now()}.wav`,{type:'audio/wav'});
}
export async function startAudioRecording():Promise<void> {
  if(recordingStarting||browserRecording||fixtureRecording||nativeRecordingActive)throw new Error('errors.operationBusy');
  if(!preview&&nativePlatform?.os==='android'){recordingStarting=true;const generation=++recordingGeneration;try{await call('start_audio_recording');if(generation!==recordingGeneration){await call('cancel_audio_recording');throw new Error('errors.recordingUnavailable');}nativeRecordingActive=true;}finally{recordingStarting=false;}return;}
  if(preview&&new URLSearchParams(location.search).get('recording')==='fixture'){fixtureRecording=true;fixtureStartedAt=performance.now();fixtureElapsed=0;fixturePaused=false;return;}
  if(!navigator.mediaDevices?.getUserMedia||typeof AudioContext==='undefined')throw new Error('errors.recordingUnavailable');
  recordingStarting=true;const generation=++recordingGeneration;
  let stream:MediaStream|null=null,context:AudioContext|null=null;
  try {
    if(!preview&&nativePlatform?.os==='macos')await call('request_microphone_permission');
    stream=await navigator.mediaDevices.getUserMedia({audio:true,video:false});
    if(generation!==recordingGeneration)throw new Error('errors.recordingUnavailable');
    context=new AudioContext();await context.resume();
    if(generation!==recordingGeneration)throw new Error('errors.recordingUnavailable');
    if(!preview)await call('start_audio_recording',{sampleRate:context.sampleRate});
    if(generation!==recordingGeneration)throw new Error('errors.recordingUnavailable');
    const source=context.createMediaStreamSource(stream),processor=context.createScriptProcessor(4096,1,1),mute=context.createGain();mute.gain.value=0;
    const recording:BrowserRecording={stream,context,source,processor,mute,queue:Promise.resolve(),pending:0,error:null,chunks:[],level:0,paused:false,batch:[],batchSamples:0};
    browserInputLevel=0;browserRecording=recording;
    processor.onaudioprocess=event=>{
      if(recording.error||recording.paused){browserInputLevel=0;return;}
      const input=event.inputBuffer.getChannelData(0),samples=new Int16Array(input.length);
      browserInputLevel=pcmLevel(input);
      recording.level=Math.min(1,Math.sqrt(input.reduce((sum,sample)=>sum+sample*sample,0)/input.length));
      for(let i=0;i<input.length;i++){const sample=Math.max(-1,Math.min(1,input[i]));samples[i]=Math.round(sample*(sample<0?32768:32767));}
      if(preview){recording.chunks.push(samples);return;}
      recording.batch.push(samples);recording.batchSamples+=samples.length;
      if(recording.batchSamples>=Math.min(Math.round(recording.context.sampleRate),32768))flushRecordingBatch(recording);
    };
    source.connect(processor);processor.connect(mute);mute.connect(context.destination);
  } catch(error) {
    stream?.getTracks().forEach(track=>track.stop());void context?.close().catch(()=>{});
    if(!preview)await call('cancel_audio_recording').catch(()=>{});
    throw microphoneError(error);
  } finally {recordingStarting=false;}
}
export async function pauseAudioRecording():Promise<void>{
  if(!preview&&nativePlatform?.os==='android'){await call('pause_audio_recording');return;}
  if(fixtureRecording){if(!fixturePaused)fixtureElapsed+=performance.now()-fixtureStartedAt;fixturePaused=true;browserInputLevel=0;return;}
  if(!browserRecording)throw new Error('errors.recordingUnavailable');browserRecording.paused=true;browserInputLevel=0;
  if(!preview&&!browserRecording.error)flushRecordingBatch(browserRecording);
}
export async function resumeAudioRecording():Promise<void>{
  if(!preview&&nativePlatform?.os==='android'){await call('resume_audio_recording');return;}
  if(fixtureRecording){if(fixturePaused)fixtureStartedAt=performance.now();fixturePaused=false;return;}
  if(!browserRecording)throw new Error('errors.recordingUnavailable');browserRecording.paused=false;
}
export async function stopAudioRecording(name:string,configuration:RecognitionConfig):Promise<AudioSelection|null> {
  if(!preview&&nativePlatform?.os==='android'){return call<AudioSelection>('stop_audio_recording',{name,configuration});}
  if(fixtureRecording){fixtureRecording=false;const samples=Int16Array.from({length:48000},(_,index)=>Math.round(Math.sin(index*2*Math.PI*440/16000)*1000));const file=recordingWav([samples],16000);return {path:registerPreviewFile(file),name:file.name};}
  const recording=browserRecording;if(!recording)throw new Error('errors.recordingUnavailable');browserRecording=null;
  closeBrowserRecording(recording);if(!preview&&!recording.error)flushRecordingBatch(recording,true);await recording.queue;
  if(recording.error){if(!preview)await call('cancel_audio_recording').catch(()=>{});throw recording.error;}
  if(!preview)return call<AudioSelection>('stop_audio_recording',{name,configuration});
  if(!recording.chunks.length)throw new Error('errors.recordingEmpty');
  const file=recordingWav(recording.chunks,recording.context.sampleRate);return {path:registerPreviewFile(file),name:file.name};
}
export async function cancelAudioRecording():Promise<void> {
  recordingGeneration++;fixtureRecording=false;
  if(!preview&&nativePlatform?.os==='android'){await call('cancel_audio_recording');nativeRecordingActive=false;return;}
  nativeRecordingActive=false;
  const recording=browserRecording;browserRecording=null;
  if(recording){closeBrowserRecording(recording);await recording.queue;}
  if(!preview)await call('cancel_audio_recording');
}
export async function discardAudioRecording(selection:AudioSelection):Promise<void> {
  if(preview){releasePreviewFile(selection.path);return;}
  await call('discard_audio_recording',{path:selection.path});
}
export async function getAudioRecordingLevel():Promise<number> {
  if(!preview&&nativePlatform?.os==='android')return nativeRecordingActive?call<number>('audio_recording_level'):0;
  return fixtureRecording?recordingInputLevel():browserRecording?.level||0;
}
export function audioSource(entry: Entry) { return preview ? previewFiles.get(entry.inputPath)?.url || '' : convertFileSrc(entry.inputPath); }
export async function resolveAudioSource(entry:Entry):Promise<string> {
  if(preview)return audioSource(entry);
  return convertFileSrc(await call<string>('prepare_audio_playback',{id:entry.id}));
}
export type NativePlayerState={duration:number;currentTime:number;playing:boolean};
export async function prepareNativePlayback(entry:Entry):Promise<NativePlayerState> {
  return call<NativePlayerState>('prepare_native_playback',{id:entry.id});
}
export async function nativePlaybackState():Promise<NativePlayerState> {return call<NativePlayerState>('native_playback_state');}
export async function playNativePlayback():Promise<void> {await call('play_native_playback');}
export async function pauseNativePlayback():Promise<void> {await call('pause_native_playback');}
export async function seekNativePlayback(seconds:number):Promise<void> {await call('seek_native_playback',{seconds});}
export async function releaseNativePlayback():Promise<void> {await call('release_native_playback');}
function downloadBlob(blob:Blob,name:string) {
  const url=URL.createObjectURL(blob),anchor=document.createElement('a');anchor.href=url;anchor.download=name;anchor.click();setTimeout(()=>URL.revokeObjectURL(url),1000);
}
export async function saveAudio(entry:Entry):Promise<void> {
  if(!preview){await call('save_audio',{id:entry.id});return;}
  const selected=previewFiles.get(entry.inputPath);if(!selected)throw new Error('errors.audioRead');
  downloadBlob(selected.file,entry.name);
}
export async function shareAudio(entry:Entry):Promise<void> {
  if(!preview){await call('share_audio',{id:entry.id});return;}
  const selected=previewFiles.get(entry.inputPath);if(!selected)throw new Error('errors.audioRead');
  const files=[new File([selected.file],entry.name,{type:selected.file.type})];
  if(navigator.canShare?.({files}))await navigator.share({files,title:entry.name});else downloadBlob(selected.file,entry.name);
}
export async function shareText(name:string,text:string):Promise<void> {
  if(!preview){await call('share_text',{name,text});return;}
  if(navigator.share)await navigator.share({title:name,text});else downloadBlob(new Blob([text],{type:'text/plain;charset=utf-8'}),name);
}
export async function pickAudio(): Promise<AudioSelection | null> {
  if(!preview&&nativePlatform?.mobile&&nativePlatform.nativeAudio)return call<AudioSelection|null>('pick_audio_file');
  if(!preview){const path=await open({multiple:false,filters:[{name:tr('Аудио'),extensions:['m4a','mp3','wav','aac','flac','ogg','mp4']}]});return path?{path}:null;}
  return new Promise(resolve => {
    const input=document.createElement('input'); input.type='file'; input.accept='audio/*,video/mp4';
    input.onchange=()=>resolve(input.files?.[0] ? {path:registerPreviewFile(input.files[0]),name:input.files[0].name} : null);
    input.oncancel=()=>resolve(null); input.click();
  });
}
export async function exportText(name: string, text: string) {
  if(!preview&&nativePlatform?.mobile){await call<boolean>('export_text',{name,content:text});return;}
  if (preview) { const url=URL.createObjectURL(new Blob([text],{type:'text/plain;charset=utf-8'})); const anchor=document.createElement('a'); anchor.href=url; anchor.download=name; anchor.click(); URL.revokeObjectURL(url); return; }
  const path=await save({defaultPath:name,filters:[{name:currentLanguage()==='ru'?'Текст':'Text',extensions:['txt']}]});
  if (path) await call('save_text',{path,content:text});
}
export function subscribe<T>(name: string, callback: (payload: T) => void) {
  if (!preview) return listen<T>(name,event=>callback(event.payload));
  const listener=(payload:unknown)=>callback(payload as T);
  if (!previewListeners.has(name)) previewListeners.set(name,new Set());
  previewListeners.get(name)!.add(listener);
  return Promise.resolve(()=>previewListeners.get(name)?.delete(listener));
}
export function subscribeAudioDrop(callback: (paths: string[]) => void) {
  if (preview||nativePlatform?.mobile) return Promise.resolve(()=>{});
  return getCurrentWebview().onDragDropEvent(event=>{if(event.payload.type==='drop') callback(event.payload.paths);});
}

export async function openExternal(url:string) { if(preview){window.open(url,'_blank','noopener,noreferrer');return;} await openUrl(url); }

export async function pickStorageParent(defaultPath:string):Promise<string|null> {
  if(!preview)return open({directory:true,multiple:false,defaultPath,title:currentLanguage()==='ru'?'Выберите папку для архива':'Choose archive parent folder'});
  return window.prompt(currentLanguage()==='ru'?'Родительская папка (предпросмотр)':'Parent folder (preview)',defaultPath);
}

export async function appVersion():Promise<string> {return preview?'0.1.0':getVersion();}
export type UpdateProgress = {current:number;total:number;finished:boolean};
export type AppUpdate = {version:string;install:(onProgress:(progress:UpdateProgress)=>void)=>Promise<void>;close:()=>Promise<void>};
export async function checkDesktopUpdate():Promise<AppUpdate|null> {
  if(preview){
    if(new URLSearchParams(window.location.search).get('update')!=='available')return null;
    return {version:'0.2.0',install:async onProgress=>{for(let current=0;current<=5;current++){onProgress({current:current*1048576,total:5*1048576,finished:current===5});await delay(120);}},close:async()=>{}};
  }
  const {check}=await import('@tauri-apps/plugin-updater');
  const update=await check({timeout:15000});if(!update)return null;
  return {version:update.version,install:async onProgress=>{
    let current=0,total=0;
    await update.downloadAndInstall(event=>{
      if(event.event==='Started'){total=event.data.contentLength||0;current=0;}
      if(event.event==='Progress')current+=event.data.chunkLength;
      onProgress({current,total,finished:event.event==='Finished'});
    });
  },close:()=>update.close()};
}
export async function restartApp() {if(preview)return;const platform=nativePlatform||await loadRuntimePlatform();if(platform.os==='macos'){await call('restart_application');return;}const {relaunch}=await import('@tauri-apps/plugin-process');await relaunch();}
export async function latestAndroidRelease():Promise<AndroidRelease|null> {return call<AndroidRelease|null>('get_latest_android_release');}
export function isNewerVersion(candidate:string,current:string):boolean {
  const parse=(value:string)=>/^v?(\d+)\.(\d+)\.(\d+)(?:-([\w.-]+))?$/.exec(value);
  const next=parse(candidate),installed=parse(current);if(!next||!installed)return false;
  for(let index=1;index<=3;index++){const difference=Number(next[index])-Number(installed[index]);if(difference!==0)return difference>0;}
  return Boolean(installed[4])&&!next[4];
}

export async function openAndroidBatterySettings():Promise<void> {if(!preview)await call('open_android_battery_settings');}
