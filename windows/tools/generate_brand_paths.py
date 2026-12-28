"""Generate native vector polyline data from upstream CC0 Simple Icons paths.
Developer-only dependency: svgpathtools. Run from repository root.
"""
import math,re
from pathlib import Path
from svgpathtools import parse_path
source=Path("Sources/Portbar/Icons/BrandPaths.swift").read_text()
icons=re.findall(r'"([^"]+)":\s*"([^"]+)"',source)
out=[]
for slug,path in icons:
    outlines=[]
    for sub in parse_path(path).continuous_subpaths():
        if not sub: continue
        points=[]
        def add(p):
            v=(round(max(0,min(24,p.real))*255/24),round(max(0,min(24,p.imag))*255/24))
            if not points or points[-1]!=v: points.append(v)
        for seg in sub:
            count=1 if seg.__class__.__name__=="Line" else max(2,min(48,math.ceil(seg.length(error=.02)/.34)))
            for i in range(count): add(seg.point(i/count))
        add(sub[-1].end)
        if len(points)>=3: outlines.append("".join("%02x%02x"%p for p in points))
    out.append((slug,";".join(outlines)))
assert len(out)==len(icons) and len(out)>=50
Path("windows/crates/portbar-app/src/brands_data.rs").write_text("// Converted from upstream Simple Icons CC0 paths; 8-bit coordinates in 24×24 viewbox.\n// Geometry remains vector, no bitmap or network asset.\npub fn paths(slug: &str) -> Option<&'static str> { Some(match slug {\n"+"".join(f'    "{k}" => "{v}",\n' for k,v in out)+'    _ => return None,\n}) }\n')
