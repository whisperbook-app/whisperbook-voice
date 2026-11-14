import json,pathlib,tempfile,subprocess,shutil,sys
from jsonschema import Draft202012Validator
from referencing import Registry,Resource
if len(sys.argv)!=2: raise SystemExit('usage: python tests/conformance_cli.py /path/to/whisperbook-contracts')
contracts=pathlib.Path(sys.argv[1])
binary=str(pathlib.Path(__file__).resolve().parents[1]/'target/debug/whisperbook-voice')
schemas={p.relative_to(contracts/'schemas').as_posix():json.loads(p.read_text()) for p in (contracts/'schemas').rglob('*.schema.json')}
registry=Registry().with_resources((s['$id'],Resource.from_contents(s)) for s in schemas.values())
def validate(name,data):Draft202012Validator(schemas[name],registry=registry).validate(data)
capabilities=json.loads(subprocess.check_output([binary,'describe']))
validate('capabilities.schema.json',capabilities)
checks=1
for lang in ['en','fr']:
 fixture=contracts/'conformance'/lang
 manifest=json.loads((fixture/'manifest.json').read_text())
 with tempfile.TemporaryDirectory() as temp:
  store=pathlib.Path(temp);shutil.copytree(fixture/'objects',store/'objects')
  grants=manifest['invocation']['request']['input_artifacts'][:]
  profile={'profile_id':'diagnostic-v1','adapter_id':'whisperbook-voice','adapter_version':capabilities['adapter_version'],'model_assets':[],'settings':{}}
  def execute(op,payload,fail=False):
   global checks
   invocation={'execution_id':'verify-'+lang,'attempt_id':'a-'+str(checks),'request':{'operation_id':op,'operation_version':1,'payload':payload,'input_artifacts':grants[:],'required_features':['diagnostic.audio'],'execution_profile':profile}}
   result=subprocess.run([binary,'execute','--store',str(store)],input=json.dumps(invocation),text=True,capture_output=True)
   events=[json.loads(line) for line in result.stdout.splitlines()]
   assert events,(result.returncode,result.stderr)
   for event in events:
    validate('event.schema.json',event);checks+=1
    if event['type'] in ['artifact','audio_chunk']:
     ref=event.get('artifact',event.get('audio'));grants.append(ref)
     if ref['media_type']=='application/json':
      value=json.loads((store/'objects'/ref['sha256']).read_text());validate('artifacts/'+ref['schema_id'].split('.')[1]+'.schema.json',value);checks+=1
   assert events[-1]['type']==('failed' if fail else 'completed'),events[-1]
   return events[-1].get('result',{}).get('output_refs',[])
  scriptref=manifest['artifacts']['script'];script=json.loads((store/'objects'/scriptref['sha256']).read_text())
  takes=[];timings=[]
  for u in script['utterances']:
   output=execute('voice.prepare',{'script':scriptref,'utterance_id':u['utterance_id']});render=next(r for r in output if r['schema_id']=='whisperbook.render_request')
   output=execute('voice.synthesize',{'render_request':render});take=next(r for r in output if r['schema_id']=='whisperbook.take');takes.append(take)
   output=execute('voice.timing',{'take':take,'render_request':render});timings.extend(r for r in output if r['schema_id']=='whisperbook.timing')
  execute('voice.export',{'script':scriptref,'takes':takes,'timings':timings,'format':'wav'})
  execute('voice.unknown',{},True)
print(f'{checks} schema checks passed; EN/FR prepare→synthesize→timing→export CLI paths and typed failure verified')
