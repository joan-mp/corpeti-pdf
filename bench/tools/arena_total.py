"""The arena's overall score by its site's formula, with this reader added. Stability,
conformance (1, 1) and interactivity (last number) are typed in below: take them from
bench/arena_v2.py."""
import json,glob,os,numpy as np,re
D=os.path.expanduser('~/projects/corpeti-bench/arena-v2/docs/'); S=os.path.expanduser('~/projects/corpeti-bench/work/lb/')
def js(n): t=open(D+n).read(); return json.loads(t[t.index('{',t.index('=')):t.rindex('}')+1])
A,E,C,I=[js(n+'.js') for n in ('datos','estabilidad','conformidad','interactividad')]; V=open(D+'visor.js').read()
P=[(p['id'],s['id'],s['pagina'],s.get('referencia')) for p in A['pruebas'] for s in p['sesiones']]
def est(l):
    if l not in E['resultados']: return None
    R=E['resultados'][l]; n=0
    for c in E['casos']:
        e=R.get(c['id']) or {}
        # stable as given, plain or under the sanitizer
        v=[x for x in (e.get('normal'),e.get('asan')) if x] if ('normal' in e or 'asan' in e) else [e]
        n+=bool(v) and all(x.get('estado')=='aguanta' and not x.get('sanitizer') for x in v)
    return n/len(E['casos'])
F=[]
for l in A['lectores']:
    if l.get('emoji'): continue
    r=[A['resultados'].get(f"{l['id']}:{p}:{s}") or {} for p,s,_,_ in P]
    d=[x['dif'] for x,q in zip(r,P) if q[3] and x.get('dif') is not None]
    c=C['resultados'].get(l['id']); i=I['resultados'].get(l['id'])
    F.append((l['nombre'],sum(x.get('clase')=='ok' for x in r)/len(P),sum(max(0,1-x/16) for x in d)/len(d) if d else None,est(l['id']),c and sum(x['clase']=='bien' for x in c.values())/len(C['pruebas']),i and i['inter']))
def ppm(f):
    b=open(f,'rb').read(); p=b.split(b'\n',3); w,h=map(int,p[1].split()); return np.frombuffer(p[3],np.uint8)[:w*h*3].reshape(h,w,3).astype(int)
d=[]
for p,s,n,q in P:
    if q:
        g=[x for x in glob.glob(S+f'{p}_{n}*.ppm')][0]; f=glob.glob(os.path.expanduser(f'~/projects/corpeti-bench/gen-round/**/referencia_{p}_p{n}.ppm'),recursive=True)[0]; d.append(abs(ppm(g)-ppm(f)).mean())
print('our differences',[round(x,2) for x in d])
F.append(('Corpeti (here)',1,sum(max(0,1-x/16) for x in d)/len(d),1,1,0.9788974526279439))
m=lambda f: np.mean([x for x in f[1:] if x is not None])
print('%-42s overall  pages  fidelity stability conformance interactivity'%'')
for f in sorted(F,key=m,reverse=True)[:12]: print(f'{f[0]:42} {100*m(f):5.1f}  ',' '.join('    - ' if x is None else f'{100*x:6.1f}  ' for x in f[1:]))
