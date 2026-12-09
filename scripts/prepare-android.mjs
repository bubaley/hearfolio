// Generated Android projects are disposable. Apply tracked branding after init.
import {cp, mkdir, readFile, writeFile} from 'node:fs/promises';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const root=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..');
const app=path.resolve(process.argv[2]||path.join(root,'src-tauri/gen/android/app/src/main'));
const resources=path.join(app,'res');
const manifestPath=path.join(app,'AndroidManifest.xml');
let manifest=await readFile(manifestPath,'utf8');
if(!manifest.includes('android.intent.action.MAIN')||!manifest.includes('android.intent.category.LAUNCHER'))throw new Error('Android manifest must expose the launcher activity');
manifest=manifest.replace(/<application\b[^>]*>/s,tag=>{
  // No Auto Backup: organization queues, mirrors and Keystore-encrypted tokens
  // are device-bound (the Keystore key never leaves the device).
  for(const [key,value] of [['icon','@mipmap/ic_launcher'],['roundIcon','@mipmap/ic_launcher_round'],['allowBackup','false']]){
    const pattern=new RegExp(`android:${key}="[^"]*"`);
    tag=pattern.test(tag)?tag.replace(pattern,`android:${key}="${value}"`):tag.replace('>',` android:${key}="${value}">`);
  }
  return tag;
});
// The OAuth deep link (hearfolio://oauth/callback) must return into the running
// activity instead of stacking a second copy of the app on top of the browser.
manifest=manifest.replace(/<activity\b[^>]*android:name="[^"]*\.MainActivity"[^>]*>/s,tag=>{
  const pattern=/android:launchMode="[^"]*"/;
  return pattern.test(tag)?tag.replace(pattern,'android:launchMode="singleTask"'):tag.replace(/>$/,' android:launchMode="singleTask">');
});
// Audio shared from other apps (voice notes, recordings) opens in the running
// app; the plugin copies the stream and the interface imports it. Audio types
// only: offering Hearfolio for every gallery video would copy whole videos into
// private storage twice; audio-only MP4 arrives as audio/mp4 anyway.
const shareActions=['android.intent.action.SEND','android.intent.action.SEND_MULTIPLE'];
const shareFilter=action=>`<intent-filter><action android:name="${action}"/><category android:name="android.intent.category.DEFAULT"/><data android:mimeType="audio/*"/><data android:mimeType="application/ogg"/></intent-filter>`;
const hasAction=(body,action)=>body.includes(`<action android:name="${action}"/>`);
manifest=manifest.replace(/(<activity\b[^>]*android:name="[^"]*\.MainActivity"[^>]*>)([\s\S]*?)(<\/activity>)/,(_,open,body,close)=>{
  // Share filters are rewritten, so a project prepared by an older version gets the current types.
  body=body.replace(/<intent-filter>(?:(?!<\/intent-filter>)[\s\S])*?android\.intent\.action\.SEND(?:_MULTIPLE)?"(?:(?!<\/intent-filter>)[\s\S])*<\/intent-filter>/g,'');
  for(const action of shareActions)if(!hasAction(body,action))body+=shareFilter(action);
  return open+body+close;
});
if(!shareActions.every(action=>hasAction(manifest,action)))throw new Error('Android manifest must let MainActivity receive shared audio');
await mkdir(resources,{recursive:true});
await cp(path.join(root,'src-tauri/icons/android'),resources,{recursive:true});
await writeFile(manifestPath,manifest);
console.log('Android launcher branding prepared');
