"""Read GSH's original frame/event files. No website-specific selectors."""
from pathlib import Path
from urllib.parse import urlparse
from hashlib import sha256
import json
import numpy as np
from PIL import Image

def read_episodes(roots):
    for root in roots:
        for path in sorted(Path(root).glob('*/events.jsonl')):
            rows = [json.loads(line) for line in path.read_text(encoding='utf8').splitlines() if line]
            if not rows or rows[-1]['event'] != 'end':
                continue                         # retain interrupted runs for inspection
            start = rows[0]
            assert start['schema'] == 1 and start['id'] == path.parent.name
            source = start['task']['source']
            yield {'id': start['id'], 'dir': path.parent, 'rows': rows,
                   'host': urlparse(source['url']).hostname if 'url' in source else source.get('app','local'),
                   'engine': start['engine'], 'task': start['task'], 'status': rows[-1]['status'],
                   'sha256': sha256(path.read_bytes()).hexdigest()}

def by(ep, event, key='step'):
    return {e[key]:e for e in ep['rows'] if e['event'] == event}

def transitions(ep):
    """Only an explicit dispatch-to-frame edge is a physical transition."""
    frames = by(ep,'frame','screen')
    reqs = by(ep,'request')
    receipts = by(ep,'dispatch')
    decisions = by(ep,'decision')
    for nxt in frames.values():
        step = nxt.get('afterStep')
        if step is None or step not in reqs or step not in receipts:
            continue
        req, ack = reqs[step], receipts[step]
        prev = frames[req['screen']]
        assert prev['screen'] == decisions[step]['screen'] < nxt['screen']
        if not ack['ok']:                         # distinct from successful no-effect inputs
            continue
        yield step, prev, req, nxt

def image(ep,frame):
    path = ep['dir']/frame['image']
    assert path.name == str(frame['screen'])+'.png' and path.parent == ep['dir']
    if sha256(path.read_bytes()).hexdigest() != frame['sha256']:
        raise ValueError('corrupt frame '+str(path))
    with Image.open(path) as im:
        im.load()
        return np.asarray(im.convert('RGB').resize((160,112),Image.Resampling.BILINEAR),dtype=np.float32)/127.5-1

def action_features(req, frame):
    # Use only pre-dispatch information. No success code, elapsed time,
    # post-action text or site ID enters the predictor.
    c=req['command']
    op=c['op']
    if op=='scroll':
        op='up' if int(c['commands'].split()[-1])>0 else 'down'
    names=['click','fill','enter','point','up','down','use']
    a=[float(op==n) for n in names]
    x=y=w=h=0.0
    role=''
    if c.get('id') and op in ('click','fill'):
        obj=frame['items'][frame['controls'][c['id']-1]]
        role=obj['role']
        if op=='fill' and role=='AXComboBox': role='AXTextField'
        if obj.get('bounds') and frame.get('size'):
            l,t,r,b=obj['bounds']
            W,H=frame['size']
            x,y,w,h=(l+r/2)/max(W,1),(t+b/2)/max(H,1),r/max(W,1),b/max(H,1)
    elif op=='point':
        x,y=[int(v)/1000 for v in c['commands'].split()[1:3]]
    a += [float(role==k) for k in ['AXButton','AXTextField','AXLink','AXCheckBox','AXTab']]
    return a+[x,y,w,h,min(len(c.get('text',''))/32,1)]

def load_labels(episodes, path):
    paths=[Path(path)] if path else {ep['dir'].parent/'verdicts.json' for ep in episodes}
    labels={}
    for file in paths:
        if not path and not file.exists(): continue
        new=json.loads(file.read_text(encoding='utf8'))
        if labels.keys() & new.keys(): raise ValueError('duplicate annotations')
        labels.update(new)
    ids={ep['id'] for ep in episodes}
    if set(labels)-ids:
        raise ValueError('unknown episode in verdicts')
    for ep in episodes:
        lab=labels.get(ep['id'],{})
        if not lab:
            continue
        if lab['verdict'] not in ('pass','fail','unknown') or not lab.get('reason'):
            raise ValueError('verdict needs evidence')
        if lab['verdict']=='pass' and ep['status']!='answered':
            raise ValueError('unfinished task marked as pass')
        if lab.get('sha256')!=ep['sha256']:
            raise ValueError('verdict does not match episode '+ep['id'])
        decisions=by(ep,'decision')
        delivered={s for s,_,_,_ in transitions(ep)}
        for s in list(lab.get('accept',[]))+list(lab.get('fix',{})):
            if int(s)<=0 or int(s) not in decisions or not decisions[int(s)]['complete']:
                raise ValueError('unknown decision in verdicts')
            cmd=decisions[int(s)]['command'].split()[0]
            if s in lab.get('accept',[]) and cmd in ('click','fill','enter','scroll','point','use') and int(s) not in delivered:
                raise ValueError('cannot accept a physical input without a confirmed transition')
        if set(lab.get('accept',[])) & set(map(int,lab.get('fix',{}))):
            raise ValueError('ambiguous supervision')
    return labels

def samples(episodes,labels,token_map=None):
    # A successful dispatch is not a positive training label. Use only
    # explicit post-run decisions accepted or corrected by the reviewer.
    verbs=dict(token_map or {})
    for ep in episodes:
        decisions=by(ep,'decision')
        for h in ep['rows']:
            if h['event']=='head' and h['step'] in decisions and decisions[h['step']]['complete']:
                fields=decisions[h['step']]['command'].split(' ')
                if not fields[0]: continue
                piece=fields[0] if h['slot']=='verb' else fields[1][0]
                verbs.setdefault(piece,h['chosen'])
    result=[]
    for ep in episodes:
        lab=labels.get(ep['id'],{})
        pending=set(lab.get('fix',{}))
        for h in ep['rows']:
            if h['event']!='head': continue
            step=h['step']
            fix=lab.get('fix',{}).get(str(step))
            if fix is not None:
                dec=by(ep,'decision')[step]
                old=dec['command'].split(' ')
                fields=fix.split(' ')
                if fields[0]==old[0]:
                    if len(fields)!=2 or fields[0] not in ('click','fill') or not fields[1].isdigit():
                        raise ValueError('specify a corrected control number or change the verb')
                    frame=by(ep,'frame','screen')[dec['screen']]
                    if not 1<=int(fields[1])<=len(frame['controls']):
                        raise ValueError('unknown corrected control')
                    if fields[1][0]==old[1][0]:
                        raise ValueError('this head cannot correct later digits of a control number')
                    if h['slot']!='target': continue
                    piece=fields[1][0]
                else:
                    if len(fields)!=1:
                        raise ValueError('a verb correction cannot also supervise its arguments')
                    if h['slot']!='verb': continue
                    piece=fields[0]
                if piece not in verbs: raise ValueError('no observed token for correction '+fix)
                target=verbs[piece]
            elif step in lab.get('accept',[]):
                target=h['chosen']
            else: continue
            choices=[v[0] for v in h['scores']]
            if target not in choices:
                raise ValueError(f"illegal correction {ep['id']} {step}: {fix}")
            if len(choices)<2: continue
            assert h['file']==f"{step}-{h['slot']}.f32" and h['slot'] in ('verb','target')
            x=np.fromfile(ep['dir']/h['file'],dtype='<f4')
            if not np.isfinite(x).all(): raise ValueError('non-finite features')
            result.append((x,choices,[v[1] for v in h['scores']],target,fix is not None,ep['id'],step,h['slot']))
            pending.discard(str(step))
        if pending:
            raise ValueError(f"missing correction features in {ep['id']} for steps {sorted(pending)}")
    return result,verbs

if __name__=='__main__':
    import argparse
    parser=argparse.ArgumentParser(description='Inspect episodes or attach separate post-run supervision')
    parser.add_argument('root',type=Path)
    parser.add_argument('--id',help='unique episode prefix')
    parser.add_argument('--verdict',choices=['pass','fail','unknown'])
    parser.add_argument('--reason')
    parser.add_argument('--accept',type=int,nargs='*',default=[])
    parser.add_argument('--fix',action='append',default=[],metavar='STEP=ACTION')
    args=parser.parse_args()
    eps=list(read_episodes([args.root]))
    matches=[ep for ep in eps if ep['id'].startswith(args.id or '')]
    if args.verdict:
        if not args.id or len(matches)!=1 or not args.reason:
            parser.error('supply a unique --id and --reason')
        ep=matches[0]
        labels=load_labels(eps,None)
        labels[ep['id']]={'sha256':ep['sha256'],'verdict':args.verdict,'reason':args.reason,
                          'accept':args.accept,'fix':dict(x.split('=',1) for x in args.fix)}
        dest=args.root/'verdicts.json'
        temp=dest.with_suffix('.tmp')
        temp.write_text(json.dumps(labels,ensure_ascii=False,indent=2)+'\n',encoding='utf8')
        samples(eps,load_labels(eps,temp))
        temp.replace(dest)
    labels=load_labels(eps,None)
    for ep in matches:
        print(ep['id'],ep['task']['goal'],ep['status'],labels.get(ep['id'],{}).get('verdict','ungraded'))
        for e in ep['rows']:
            if e['event']=='frame': print(' ',e['image'],e['title'])
            if e['event']=='decision': print('  ',e['step'],e['command'])
            if e['event']=='dispatch' and not e['ok']: print('  ',e.get('error'))
