import test from 'node:test';
import assert from 'node:assert/strict';
import {RecordingSaves} from '../src/recording-saves.ts';
import {NativeRecordingOrder} from '../src/recorder-meter.ts';

test('a late poll cannot restore a finished save or dismiss the next one',()=>{
  const saves=new RecordingSaves();
  const first={revision:1,pending:['a'],recent:[]};
  const done={revision:3,id:'a',error:null,localOnly:false};
  const latest={revision:3,pending:['b'],recent:[done]};
  assert.deepEqual(saves.apply(first),[]);
  assert.deepEqual(saves.apply(latest),[done]);
  assert.equal(saves.apply(first),null);
  assert.equal(saves.apply(latest),null);
  assert.deepEqual(saves.pending,['b']);
  const failed={revision:4,id:'b',error:'disk',localOnly:false};
  assert.deepEqual(saves.apply({revision:4,pending:[],recent:[done,failed]}),[failed]);
  assert.deepEqual(saves.pending,[]);
});

test('a suspended view reconciles all completions once, even with no live encoder',()=>{
  const saves=new RecordingSaves();
  const recent=[{revision:2,id:'a',error:'interrupted',localOnly:false},{revision:4,id:'b',error:null,localOnly:true}];
  const snapshot={revision:4,pending:[],recent};
  assert.deepEqual(saves.apply(snapshot),recent);
  assert.equal(saves.apply(snapshot),null);
  assert.deepEqual(saves.apply({...snapshot,revision:5,pending:['c']}),[]);
});

test('a notification stop acknowledged before the first live poll unlocks the recorder',()=>{
  const order=new NativeRecordingOrder();
  order.accept({state:'idle',stateRevision:4});
  order.beginStart();
  assert.equal(order.accept({state:'idle',stateRevision:5}),false);
  order.confirmStart();
  assert.equal(order.accept({state:'idle',stateRevision:4}),false);
  assert.equal(order.accept({state:'idle',stateRevision:8,path:''}),true);
  order.beginStart();
  assert.equal(order.accept({state:'recording',stateRevision:10,path:'second.wav'}),true);
  assert.equal(order.accept({state:'idle',stateRevision:8}),false);
});
