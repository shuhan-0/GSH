// A local PDF with real AcroForm widgets. No scripts or embedded links.
export function form(label){
 const stream=s=>'<< /Length '+Buffer.byteLength(s)+' >>\nstream\n'+s+'\nendstream'
 const page=(n,content,extra='')=>'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /Helv 4 0 R >> >> /Contents '+content+' 0 R '+extra+' >>'
 const o=[
 '<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 7 0 R] /NeedAppearances true /DR << /Font << /Helv 4 0 R >> >> /DA (/Helv 20 Tf 0 g) >> >>',
 '<< /Type /Pages /Count 2 /Kids [3 0 R 8 0 R] >>',
 page(1,5,'/Annots [6 0 R 7 0 R]'),
 '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
 stream('0.09 0.18 0.25 rg 0 680 600 120 re f 1 g BT /Helv 27 Tf 40 728 Td (GSH    /    DOCUMENT '+label+') Tj ET 0 g BT /Helv 18 Tf 50 620 Td (Editor 01) Tj 0 -150 Td (Editor 02) Tj ET 50 540 500 60 re S 50 390 500 60 re S'),
 ...[540,390].map((y,i)=>'<< /Type /Annot /Subtype /Widget /FT /Tx /F 4 /T (field'+i+') /P 3 0 R /Rect [50 '+y+' 550 '+(y+60)+'] /DA (/Helv 20 Tf 0 g) /V () >>'),
 page(2,9),
 stream('0.05 0.52 0.47 rg 0 0 600 800 re f 1 g BT /Helv 32 Tf 40 600 Td (SECOND PAGE '+label+') Tj ET')]
 let s='%PDF-1.7\n',offsets=[]
 o.forEach((obj,i)=>{offsets.push(s.length);s+=(i+1)+' 0 obj\n'+obj+'\nendobj\n'})
 const x=s.length
 return Buffer.from(s+'xref\n0 '+(o.length+1)+'\n0000000000 65535 f \n'+offsets.map(n=>String(n).padStart(10,'0')+' 00000 n \n').join('')+'trailer\n<< /Size '+(o.length+1)+' /Root 1 0 R >>\nstartxref\n'+x+'\n%%EOF\n')
}
