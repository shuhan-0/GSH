"""Train a Qwen action LoRA and a small visual joint-embedding predictor.
Both branches use the same local episodes but different supervision.
"""
import argparse
import copy
import json
from pathlib import Path
import struct
import numpy as np
import torch
from torch import nn
from torch.nn import functional as F
from experience import read_episodes, by, samples, load_labels, transitions, image, action_features

torch.set_num_threads(2)

def visual_batch(eps):
    xs, actions, ys, index = [],[],[],[]
    for ep in eps:
        frames = {f['screen']:image(ep,f) for f in by(ep,'frame','screen').values()}
        for step,prev,req,nxt in transitions(ep):
            xs.append(frames[prev['screen']])
            actions.append(action_features(req,prev))
            ys.append(frames[nxt['screen']])
            index.append((ep['id'],step,prev['screen'],nxt['screen']))
    if not xs: raise ValueError('no confirmed transitions with before and after frames')
    conv=lambda x:torch.from_numpy(np.stack(x)).permute(0,3,1,2).contiguous()
    return conv(xs),torch.tensor(actions,dtype=torch.float32),conv(ys),index

class World(nn.Module):
    """EMA target encoder and action-conditioned JEPA in a shared latent space."""
    def __init__(self,num_actions):
        super().__init__()
        self.enc=nn.Sequential(nn.Conv2d(3,16,5,3,2),nn.GroupNorm(4,16),nn.GELU(),
            nn.Conv2d(16,24,3,2,1),nn.GroupNorm(4,24),nn.GELU(),
            nn.Conv2d(24,32,3,2,1),nn.GELU(),nn.AdaptiveAvgPool2d((3,4)),
            nn.Flatten(),nn.Linear(384,48),nn.LayerNorm(48,elementwise_affine=False))
        self.target=copy.deepcopy(self.enc).requires_grad_(False)
        def head():
            return nn.Sequential(nn.Linear(48+num_actions,96),nn.GELU(),nn.Linear(96,48))
        self.predict=head()
        # Matched capacity, identical initial weights and the same encoder.
        # This control only gets a pre-action state, never the action.
        self.blind=copy.deepcopy(self.predict)
    def future(self,z,a):
        return z+self.predict(torch.cat([z,a],1))
    def baseline(self,z,a):
        return z+self.blind(torch.cat([z,torch.zeros_like(a)],1))
    def loss(self,x,a,y):
        z=self.enc(x)
        nxt=self.target(y)
        predicted=self.future(z,a)
        # Penalize collapsing batch variance across episodes. Target is detached.
        spread=F.relu(.5-z.var(0,unbiased=False).add(1e-4).sqrt()).mean()
        return F.mse_loss(predicted,nxt)+.25*spread
    @torch.no_grad()
    def update_target(self):
        for t,p in zip(self.target.parameters(),self.enc.parameters()):
            t.lerp_(p,.05)
    @torch.no_grad()
    def observe(self,batch):
        x,a,y,index=batch
        z=self.enc(x)
        nxt=self.target(y)
        shift=self.future(z,a)
        dist=lambda l,r:(l-r).square().mean(1)
        # Matched predictors are refit on frozen features before this test.
        err=dist(shift,nxt)
        blind=dist(self.baseline(z,a),nxt)
        previous=self.target(x)
        same=dist(previous,nxt)
        expected=dist(previous,shift)
        mismatches=[]
        within=[]
        for offset in range(1,len(a)):
            wrong=a.roll(offset,0)
            # Compare only with actually different actions.
            mask=(a!=wrong).any(1)
            if mask.any():
                diff=dist(self.future(z,wrong),nxt)-err
                mismatches.append(diff[mask])
                same_op=mask & (a[:,:7]==wrong[:,:7]).all(1)
                if same_op.any(): within.append(diff[same_op])
        delta=torch.cat(mismatches) if mismatches else None
        local=torch.cat(within) if within else None
        summary={'pairs':len(index),'latent_mse':err.mean().item(),'no_action_mse':blind.mean().item(),
            'copy_mse':same.mean().item(),'mean_target_std':nxt.std(0,unbiased=False).mean().item(),
            'wrong_action_minus_true_mse':delta.mean().item() if delta is not None else None,
            'action_rank_accuracy':(delta>0).float().mean().item() if delta is not None else None,
            'same_verb_rank_accuracy':(local>0).float().mean().item() if local is not None else None}
        rows=[]
        for i,(eid,s,b,c) in enumerate(index):
            rows.append({'id':eid,'step':s,'before':b,'after':c,'prediction_error':err[i].item(),
                         'predicted_change':expected[i].item(),'observed_change':same[i].item(),
                         'no_action_error':blind[i].item()})
        return summary,rows

class Adapter(nn.Module):
    """Frozen GGUF logits plus B @ A @ h on a subset of output rows."""
    def __init__(self,width,ids,rank):
        super().__init__()
        self.ids=ids
        self.index={v:i for i,v in enumerate(ids)}
        self.A=nn.Parameter(torch.randn(rank,width)*.003)
        self.B=nn.Parameter(torch.zeros(len(ids),rank))
    def batch(self,data):
        if not data: return None
        x=torch.tensor(np.stack([r[0] for r in data]))
        size=max(len(r[1]) for r in data)
        # Untrained rows receive exactly zero update.
        ids=torch.full((len(data),size),len(self.ids),dtype=torch.long)
        scores=torch.full(ids.shape,-torch.inf)
        labels=[]
        for i,(_,options,base,label,*_) in enumerate(data):
            ids[i,:len(options)]=torch.tensor([self.index.get(o,len(self.ids)) for o in options])
            scores[i,:len(options)]=torch.tensor(base)
            labels.append(options.index(label))
        return x,ids,scores,torch.tensor(labels)
    def forward(self,batch):
        x,ids,base,_=batch
        delta=F.pad(F.linear(F.linear(x,self.A),self.B),(0,1))
        return base+delta.gather(1,ids)
    def save_binary(self,path):
        with path.open('wb') as f:
            f.write(struct.pack('<4I',0x314C5347,self.A.shape[1],self.A.shape[0],len(self.ids)))
            f.write(np.array(self.ids,dtype='<i4').tobytes())
            for p in (self.A,self.B):
                f.write(p.detach().numpy().astype('<f4').tobytes())
    @torch.no_grad()
    def evaluate(self,data):
        if not data: return None
        batch=self.batch(data)
        _,_,base,label=batch
        updated=self(batch)
        old,new=base.argmax(1),updated.argmax(1)
        fixes=torch.tensor([r[4] for r in data])
        score=lambda pred:{'nll':F.cross_entropy(pred,label).item(),
          'correct':int((pred.argmax(1)==label).sum())}
        return {'slots':len(data),'corrections':sum(d[4] for d in data),
            'base':score(base),'adapted':score(updated),
            'flips':int((old!=new).sum()),
            'corrections_matched':int((fixes & (new==label)).sum()),
            'accepted_lost':int((~fixes & (old==label) & (new!=label)).sum())}

def fit(episodes,labels,steps,rank,seed):
    torch.manual_seed(seed)
    batch=visual_batch(episodes)
    x,a,y,_=batch
    if len(x)<2: raise ValueError('need at least two transitions')
    data,verbs=samples(episodes,labels)
    ids=sorted({i for row in data for i in row[1]})
    policy=Adapter(len(data[0][0]),ids,rank) if data else None
    heads=policy.batch(data) if policy else None
    world=World(a.shape[1])
    ow=torch.optim.AdamW([*world.enc.parameters(),*world.predict.parameters()],lr=.001)
    op=torch.optim.AdamW(policy.parameters(),lr=.002) if policy else None
    for _ in range(steps):
        # Separate optimizers. No success signal from the world loss and no
        # reward for an action simply because it was easy to predict.
        if op: op.zero_grad()
        ow.zero_grad()
        idx=torch.randperm(len(x))[:24]
        wl=world.loss(x[idx],a[idx],y[idx])
        pl=F.cross_entropy(policy(heads),heads[-1]) if policy else 0
        if not torch.isfinite(wl+pl): raise ValueError('nonfinite loss')
        (wl+pl).backward()
        if op:
            torch.nn.utils.clip_grad_norm_(policy.parameters(),1.)
            op.step()
        ow.step()
        world.update_target()
    # Give both action-aware and action-blind heads the same fixed features,
    # initialization and optimization budget. Discard the pretraining head.
    world.predict.load_state_dict(world.blind.state_dict())
    refit=torch.optim.AdamW([*world.predict.parameters(),*world.blind.parameters()],lr=.003)
    with torch.no_grad():
        z,nxt=world.enc(x),world.target(y)
    for _ in range(steps):
        refit.zero_grad()
        loss=F.mse_loss(world.future(z,a),nxt)+F.mse_loss(world.baseline(z,a),nxt)
        loss.backward()
        refit.step()
    return policy,world,verbs

def assess(policy,world,eps,labels,out,name,token_map):
    data,_=samples(eps,labels,token_map)
    metrics,rows=world.observe(visual_batch(eps))
    detail={'episodes':len(eps),'policy':policy.evaluate(data) if policy else None,'jepa':metrics,
      'tasks':[{'id':e['id'],'host':e['host'],'sha256':e['sha256'],
        'verdict':labels.get(e['id'],{}).get('verdict','unknown')} for e in eps]}
    save(out/(name+'.json'),detail)
    with (out/(name+'-effects.jsonl')).open('w',encoding='utf8') as f:
        for r in rows: f.write(json.dumps(r)+'\n')
    print(name,json.dumps({k:v for k,v in detail.items() if k!='tasks'}))
def save(path,doc):
    path.write_text(json.dumps(doc,indent=2,ensure_ascii=False)+'\n',encoding='utf8')

def main():
    p=argparse.ArgumentParser()
    p.add_argument('mode',choices=['train','evaluate'])
    p.add_argument('roots',nargs='+')
    p.add_argument('--out',type=Path,required=True)
    p.add_argument('--labels')
    p.add_argument('--seed',type=int,default=31)
    p.add_argument('--steps',type=int,default=80)
    p.add_argument('--rank',type=int,default=4)
    args=p.parse_args()
    eps=list(read_episodes(args.roots))
    if not eps or len(set(e['id'] for e in eps))!=len(eps): raise ValueError('missing or duplicate episodes')
    if len({e['engine']['model'] for e in eps})!=1 or any(e['engine'].get('adapter') for e in eps):
        raise ValueError('use a single frozen, unadapted base model')
    model=eps[0]['engine']['model']
    out=args.out
    labels=load_labels(eps,args.labels)
    if args.mode=='train':
        if not (1<=args.rank<=128 and args.steps>0): raise ValueError('invalid training options')
        policy,world,verbs=fit(eps,labels,args.steps,args.rank,args.seed)
        out.mkdir(parents=True,exist_ok=False)
        if policy: policy.save_binary(out/'actions.gsl')
        ckpt={'model':model,'ids':policy.ids if policy else [],'rank':args.rank,'width':policy.A.shape[1] if policy else 0,
              'action_width':world.predict[0].in_features-48,'hosts':sorted({e['host'] for e in eps}),
              'seed':args.seed,'steps':args.steps,'verb_tokens':verbs}
        save(out/'config.json',ckpt)
        save(out/'labels.json',labels)
        torch.save({'policy':policy.state_dict() if policy else None,'world':world.state_dict()},out/'weights.pt')
        assess(policy,world,eps,labels,out,'training',verbs)
    else:
        ckpt=json.loads((out/'config.json').read_text(encoding='utf8'))
        if ckpt['model']!=model or set(ckpt['hosts'])&{e['host'] for e in eps}:
            raise ValueError('base model mismatch or overlapping training host')
        policy=Adapter(ckpt['width'],ckpt['ids'],ckpt['rank']) if ckpt['ids'] else None
        world=World(ckpt['action_width'])
        state=torch.load(out/'weights.pt',map_location='cpu',weights_only=True)
        if policy: policy.load_state_dict(state['policy'])
        world.load_state_dict(state['world'])
        assess(policy,world,eps,labels,out,'held-out',ckpt['verb_tokens'])
if __name__=='__main__':
    main()
