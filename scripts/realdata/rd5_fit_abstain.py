"""DEV-only: logistic abstention over (coverage, missing, row_key) of the top result under the chosen weights."""
import sys; sys.path.insert(0, "C:/Users/skathera/kw/brain-recall-fix/scripts/realdata")
import json, pickle, math, random
import rd_run as R
qs={q["id"]:q for q in json.load(open("C:/Users/skathera/kw/brain-recall-fix/scripts/realdata/data/q_test.json"))}
r0,_=pickle.load(open(sys.argv[1],"rb")); W=dict(bm25_norm=.5,coverage=2,row_key=.5,e1=2)
rows=[]
for r in r0:
    q=qs[r["id"]]; x=max(r["new"]["results"],key=lambda x:sum(w*x["parts"][k] for k,w in W.items())); q["_g"]=q["gold"]; p=x["parts"]
    rows.append(((1,p["coverage"],p["missing"],p["row_key"]),int(R.judge(q,x["text"])),q["kind"]))
def fit(rs,l2=0.02,it=6000,lr=.5):
    w=[0.0]*4; n1=sum(y for _,y,_ in rs); n0=len(rs)-n1
    for _ in range(it):
        g=[0.0]*4
        for f,y,_ in rs:
            e=1/(1+math.exp(-sum(a*b for a,b in zip(w,f))))-y; c=1/(2*(n1 if y else n0))
            for i in range(4): g[i]+=c*e*f[i]
        w=[a-lr*(b+(l2*a if i else 0)) for i,(a,b) in enumerate(zip(w,g))]
    return w
def bal(w,rs,t=.5):
    s=lambda f:1/(1+math.exp(-sum(a*b for a,b in zip(w,f))))>=t
    a=[r for r in rs if not r[2].startswith("absent")]; d=[r for r in rs if r[2].startswith("absent")]
    return sum(s(f) and y for f,y,_ in a),len(a),sum(s(f) and not y for f,y,_ in a),sum(not s(f) for f,_,_ in d),len(d)
for l2 in (.001,.003,.01,.03):
    w=fit(rows,l2); print(l2,[round(x,2) for x in w],[(t,bal(w,rows,t)) for t in (.3,.4,.5,.6,.7)])
random.Random(1).shuffle(rows); cv=[0]*5
for i in range(5):
    te=rows[i::5]; w=fit([r for j,r in enumerate(rows) if j%5!=i],.003,3000); cv=[a+b for a,b in zip(cv,bal(w,te))]
print("5-fold (l2 .003, t .5):",cv)
for f,y,k in sorted(rows,key=lambda r:-r[0][1]):
    if k.startswith("absent") and f[1]>.8 or (not k.startswith("absent") and f[1]<.95): print([round(v,2) for v in f[1:]],y,k)
