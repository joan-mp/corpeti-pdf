"""Times, CPU and memory for maps and arena pages, medians of 9, runs interleaved.
usage: times.py OLD NEW"""
import os
import subprocess,re,statistics as st,sys
B=os.path.expanduser('~/projects/corpeti-bench/'); S=os.path.expanduser('~/projects/corpeti-bench/work/')
F=[(m,f'{B}maps/{m}/{m}.pdf','1','2000') for m in ('vaccination_sites','geology_fraser','topo_canyon','topo_manhattan','topo_wetlands','geology_arkansas','geology_deathvalley','park_valley_forge','plan_mislata','icemap')]+[(n,f'{B}arena-round/singularidad_{n}.pdf',p,'1000') for n,p in (('babel','2'),('infinito','999999'),('abismo','1'),('ovillo','1'),('fractal','1'),('firmamento','1'))]
for n,f,p,z in F:
    r={}
    for i in range(9):
        for b in sys.argv[1:]:
            o=subprocess.run(['/usr/bin/time','-f','%U %S %M',b,'render',f,p,S+'x.ppm',z],capture_output=True,text=True).stderr
            u,k,m=o.split()[-3:]
            r.setdefault(b,[]).append((float(re.search(r'in ([\d.]+) ms',o).group(1)),float(u)+float(k),int(m)/1024))
    print(f'{n:20}',' | '.join('%.1f ms %.2f s %.0f MB'%tuple(st.median(x[i] for x in v) for i in range(3)) for v in r.values()),flush=True)
