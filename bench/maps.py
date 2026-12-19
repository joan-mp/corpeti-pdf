#!/usr/bin/env python3
"""Real maps and plans: aerial photos, shaded relief and dense vectors.

    maps.py get            download what is missing (about 750 MB)
    maps.py ref            render each with Poppler, to compare with
    maps.py [NAME...]      time ours, and compare with Poppler

They are public, but stay out of the repository: ../corpeti-bench/maps.
CORPETI_ALL_LAYERS=1 also shows layers that are off, such as the photos of
US Topo maps (Poppler has no such thing: ignore the difference then).
"""
import os, subprocess, sys
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
DIR = os.path.join(HERE, "../../corpeti-bench/maps")
BIN = os.environ.get("CORPETI", os.path.join(HERE, "../target/release/corpeti"))
SIZE = "2000"
MAPS = {
    "geology_arkansas": "https://pubs.usgs.gov/sim/3382/sim3382_sheet1_hillshade.pdf",
    "geology_deathvalley": "https://pubs.usgs.gov/sim/3013/downloads/SIM3013_fsr.pdf",
    "geology_fraser": "https://pubs.usgs.gov/sim/3130/downloads/SIM3130_map_hillshade.pdf",
    "geology_michie": "https://upload.wikimedia.org/wikipedia/commons/c/c6/Michie%2C_Tennessee_Geological_Survey_Map_%282016%29.pdf",
    "icemap": "https://bug857031.bmoattachments.org/attachment.cgi?id=732270",
    "park_north_manitou": "https://upload.wikimedia.org/wikipedia/commons/6/65/NPS_north-manitou-island-topographic-map.pdf",
    "park_valley_forge": "https://upload.wikimedia.org/wikipedia/commons/c/ce/NPS_valley-forge-map.pdf",
    "plan_mislata": "https://upload.wikimedia.org/wikipedia/commons/6/66/Planol-pgou-mislata.pdf",
    "scan_ankara_1924": "https://upload.wikimedia.org/wikipedia/commons/3/35/Ankara_city_map_1924.pdf",
    "topo_canyon": "https://prd-tnm.s3.amazonaws.com/StagedProducts/Maps/USTopo/PDF/AZ/AZ_Bright_Angel_Point_20210826_TM_geo.pdf",
    "topo_manhattan": "https://prd-tnm.s3.amazonaws.com/StagedProducts/Maps/USTopo/PDF/NJ/NJ_Weehawken_20230611_TM_geo.pdf",
    "topo_rockies": "https://prd-tnm.s3.amazonaws.com/StagedProducts/Maps/USTopo/PDF/CO/CO_Gold_Hill_20220325_TM_geo.pdf",
    "topo_scan_1984": "https://prd-tnm.s3.amazonaws.com/StagedProducts/Maps/HistoricalTopo/PDF/AZ/100000/AZ_Grand%20Canyon_315261_1984_100000_geo.pdf",
    "topo_wetlands": "https://prd-tnm.s3.amazonaws.com/StagedProducts/Maps/USTopo/PDF/LA/LA_Leeville_20250227_TM_geo.pdf",
    "vaccination_sites": "https://upload.wikimedia.org/wikipedia/commons/b/bc/Map_of_COVID-19_vaccination_sites_in_England.pdf",
}


def pdf(n):
    return f"{DIR}/{n}/{n}.pdf"


def run(cmd, limit=200):
    """Seconds, CPU seconds and peak megabytes."""
    r, w = os.pipe()
    p = subprocess.run(["/usr/bin/time", "-q", "-o", f"/proc/self/fd/{w}", "-f", "%e %U %S %M", "timeout", str(limit), *cmd], pass_fds=[w], capture_output=True)
    os.close(w)
    t = os.read(r, 4096).decode().split()
    os.close(r)
    return float(t[0]), float(t[1]) + float(t[2]), int(t[3]) // 1024


def ppm(f):
    with open(f, "rb") as h:
        _, size, _, data = h.read().split(b"\n", 3)
    w, h = map(int, size.split())
    return np.frombuffer(data, np.uint8)[: w * h * 3].reshape(h, w, 3).astype(np.float32)


def small(a, k=4):
    h, w = a.shape[0] // k, a.shape[1] // k
    return a[: h * k, : w * k].reshape(h, k, w, k, 3).mean((1, 3))


def main():
    what = sys.argv[1:]
    if what == ["get"]:
        for n, url in MAPS.items():
            if not os.path.exists(pdf(n)):
                os.makedirs(os.path.dirname(pdf(n)), exist_ok=True)
                subprocess.run(["curl", "-sSfL", "-A", "Mozilla/5.0 (X11; Linux x86_64)", "-o", pdf(n), url])
        return
    if what == ["ref"]:
        with open(f"{DIR}/poppler.txt", "w") as out:
            for n in MAPS:
                t, _, mb = run(["pdftoppm", "-singlefile", "-f", "1", "-l", "1", "-scale-to", SIZE, pdf(n), f"{DIR}/{n}/poppler"])
                print(n, t, mb, file=out)
        return
    ref = {a: (float(b), int(c)) for a, b, c in (l.split() for l in open(f"{DIR}/poppler.txt"))}
    print(f"{'':20} {'ours s':>7} {'CPU s':>7} {'MB':>6}   {'poppler s':>9} {'MB':>4}   mean difference")
    for n in what or MAPS:
        out = f"{DIR}/{n}/ours.ppm"
        t, cpu, mb = min(run([BIN, "render", pdf(n), "1", out, SIZE]) for _ in range(3))
        a, b = ppm(out), ppm(f"{DIR}/{n}/poppler.ppm")
        h, w = min(a.shape[0], b.shape[0]), min(a.shape[1], b.shape[1])
        d = np.abs(small(a[:h, :w]) - small(b[:h, :w])).mean()
        print(f"{n:20} {t:7.2f} {cpu:7.2f} {mb:6}   {ref[n][0]:9.2f} {ref[n][1]:4}   {d:.2f}", flush=True)


main()
