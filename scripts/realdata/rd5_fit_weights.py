"""DEV-only fit of ranking weights and the abstention model from the top-100 parts of a dev run."""
import sys, os; sys.path.insert(0, "C:/Users/skathera/kw/brain-recall-fix/scripts/realdata")
import json, pickle, itertools, math
import rd_run as R
qs={q["id"]:q for q in json.load(open("C:/Users/skathera/kw/brain-recall-fix/scripts/realdata/data/q_test.json"))}
r0,r1=pickle.load(open(sys.argv[1],"rb"))
def prep(rows,key):
    out=[]
    for r in rows:
        q=qs[r["id"]]
        if q["gold"] is None or q.get(key) is None: continue
        q["_g"]=q[key]
        out.append([(tuple(x["parts"][k] for k in ("bm25_norm","coverage","pairs","row_key","e1")),bool(R.judge(q,x["text"])),x["event_id"]) for x in r["new"]["results"]])
    return out
A,B=prep(r0,"gold"),prep(r1,"gold_later")
print("reachable in top100: T0 %d/%d T1 %d/%d"%(sum(any(g for _,g,_ in c) for c in A),len(A),sum(any(g for _,g,_ in c) for c in B),len(B)))
def ev(S,w):
    n=0;m=[]
    for c in S:
        s=[(sum(a*b for a,b in zip(w,f)),g) for f,g,_ in c]
        good=max((x for x,g in s if g),default=-9); bad=max((x for x,g in s if not g),default=-9)
        n+=good>bad+1e-9
        m.append(sum(1 for x,g in s if not g and x>=good) + 1 if good>-9 else 999)
    return n,sum(1/x for x in m)/len(m)
res=[]
for w in itertools.product((0,.5,1,2),(0,.5,1,2),(0,.5,1,2),(0,.25,.5,1),(0,.5,1,2)):
    if sum(w)==0: continue
    a,ma=ev(A,w); b,mb=ev(B,w); res.append((a+b,round(ma+mb,4),a,b,w))
res.sort(key=lambda x:(-x[0],-x[1],sum(x[4])))
print("(sum, mrr, T0, T1, (bm25,cov,pair,key,e1))")
for x in res[:12]: print(x)
for name,w in dict(bm25=(1,0,0,0,0),cov=(0,1,0,0,0),e1=(0,0,0,0,1),bm25_cov=(1,1,0,0,0),bm25_cov_pair=(1,1,1,0,0),default=(1,1,1,.5,1)).items(): print(name,ev(A,w)[0],ev(B,w)[0])
best=[x for x in res if x[0]>=res[0][0]-2]; print("within 2 of best:",len(best)); 
for e in (0,.5,1,2): print(" e1",e,max((x[:5] for x in res if x[4][4]==e),default=None))
