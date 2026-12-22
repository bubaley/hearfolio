export type SaveCompletion={id:string;revision:number;error:string|null;localOnly:boolean};
export type SaveSnapshot={revision:number;pending:string[];recent:SaveCompletion[]};

/** Events are wake-ups. Only a newer authoritative snapshot changes the list.
 * A completion can refresh history, never take control of the current recorder. */
export class RecordingSaves {
  private revision=-1;
  pending:string[]=[];
  apply(snapshot:SaveSnapshot){
    if(snapshot.revision<=this.revision)return null;
    const finished=snapshot.recent.filter(item=>item.revision>this.revision);
    this.revision=snapshot.revision;
    this.pending=snapshot.pending;
    return finished;
  }
}
