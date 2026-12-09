import test from 'node:test';
import assert from 'node:assert/strict';
import {mkdtemp,readFile,writeFile,rm} from 'node:fs/promises';
import {execFileSync} from 'node:child_process';
import {tmpdir} from 'node:os';
import path from 'node:path';
test('generated Android branding survives repeated preparation',async()=>{
  const directory=await mkdtemp(path.join(tmpdir(),'hearfolio-android-icons-'));
  try{
    const manifest=path.join(directory,'AndroidManifest.xml');
    await writeFile(manifest,'<manifest><application android:icon="@mipmap/default" android:allowBackup="true"><activity android:name=".MainActivity" android:launchMode="standard"><intent-filter><action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/></intent-filter><intent-filter><action android:name="android.intent.action.SEND"/><category android:name="android.intent.category.DEFAULT"/><data android:mimeType="audio/*"/><data android:mimeType="video/mp4"/></intent-filter></activity></application></manifest>');
    for(let run=0;run<2;run++)execFileSync(process.execPath,['scripts/prepare-android.mjs',directory]);
    const source=await readFile(manifest,'utf8');
    assert.equal(source.match(/android:icon=/g)?.length,1);
    assert.equal(source.match(/android:roundIcon=/g)?.length,1);
    assert.ok(source.includes('@mipmap/ic_launcher'));
    assert.equal(source.match(/android:allowBackup="false"/g)?.length,1);
    assert.equal(source.match(/android:launchMode="singleTask"/g)?.length,1);
    assert.doesNotMatch(source,/launchMode="standard"/);
    // Shared audio opens MainActivity; filters are added once, inside that activity.
    const activity=/<activity\b[^>]*\.MainActivity[\s\S]*?<\/activity>/.exec(source)?.[0]||'';
    assert.equal(activity.match(/android\.intent\.action\.SEND"/g)?.length,1);
    assert.equal(activity.match(/android\.intent\.action\.SEND_MULTIPLE"/g)?.length,1);
    assert.equal(activity.match(/android:mimeType="audio\/\*"/g)?.length,2);
    assert.ok(activity.includes('android.intent.category.DEFAULT'));
    // A share filter from an older preparation (with video/mp4) is rewritten; the launcher filter stays.
    assert.doesNotMatch(activity,/video\//);
    assert.ok(activity.includes('android.intent.category.LAUNCHER'));
    assert.deepEqual(await readFile(path.join(directory,'res/mipmap-xxxhdpi/ic_launcher.png')),await readFile('src-tauri/icons/android/mipmap-xxxhdpi/ic_launcher.png'));
    assert.deepEqual(await readFile(path.join(directory,'res/mipmap-anydpi-v26/ic_launcher.xml')),await readFile('src-tauri/icons/android/mipmap-anydpi-v26/ic_launcher.xml'));
    for(const resource of ['drawable/hearfolio_launcher_foreground.xml','drawable/hearfolio_launcher_legacy.xml','mipmap-anydpi/ic_launcher.xml','mipmap-anydpi/ic_launcher_round.xml','mipmap-anydpi-v26/ic_launcher_round.xml']){
      assert.deepEqual(await readFile(path.join(directory,'res',resource)),await readFile(path.join('src-tauri/icons/android',resource)));
    }
    await writeFile(manifest,'<manifest><application/></manifest>');
    assert.throws(()=>execFileSync(process.execPath,['scripts/prepare-android.mjs',directory],{stdio:'pipe'}),/launcher/);
  }finally{await rm(directory,{recursive:true,force:true});}
});
test('audio share provider stays separate from the generated Tauri provider',async()=>{
  const manifest=await readFile('src-tauri/tauri-plugin-recording/android/src/main/AndroidManifest.xml','utf8');
  const provider=/<provider\b[^>]*android:name="([^"]+)"[^>]*>/.exec(manifest);
  assert.ok(provider,'share provider must be declared');
  // Android merges providers by android:name. The generated app already uses
  // androidx.core.content.FileProvider with a different authority and XML paths.
  assert.notEqual(provider[1],'androidx.core.content.FileProvider');
  const source=await readFile(`src-tauri/tauri-plugin-recording/android/src/main/java/${provider[1].replaceAll('.','/')}.kt`,'utf8');
  assert.match(source,/class\s+HearfolioFileProvider\s*:\s*FileProvider\(\)/);
  assert.match(provider[0],/android:authorities="\$\{applicationId\}\.hearfolio\.files"/);
  const paths=await readFile('src-tauri/tauri-plugin-recording/android/src/main/res/xml/hearfolio_share_paths.xml','utf8');
  assert.match(paths,/<cache-path\b[^>]*path="hearfolio-shares\/"/);
  assert.doesNotMatch(paths,/<(?:root|files|external)-path\b/);
});
