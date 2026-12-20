// Image utilities for the existing sketch and virtual view protocols.
// System.Drawing and the JSON decoder ship with the Windows .NET Framework.
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;

class Mark {
    public string kind, text;
    public float[] points;
    public int color;
    public float width;
}

class Render {
    public Mark[] marks;
    public double[] view, crop;
    public uint window;

    static Rectangle Clip(double[] area, int w,int h) {
        int left=(int)Math.Floor(area[0]*w),top=(int)Math.Floor(area[1]*h);
        return Rectangle.Intersect(new Rectangle(0,0,w,h),Rectangle.FromLTRB(left,top,
            (int)Math.Ceiling(area[2]*w),(int)Math.Ceiling(area[3]*h)));
    }
    void Draw(Graphics g,int w,int h) {
        g.SmoothingMode=SmoothingMode.AntiAlias;
        g.TextRenderingHint=TextRenderingHint.AntiAliasGridFit;
        double unit=Math.Max(w/view[2],h/view[3])/1000;
        foreach(var m in marks){
            var p=new PointF[m.points.Length/2];
            for(int i=0;i<p.Length;i++)
                p[i]=new PointF((float)((m.points[2*i]-view[0])*w/view[2]),(float)((m.points[2*i+1]-view[1])*h/view[3]));
            float width=(float)Math.Max(1,Math.Min(2048,m.width*unit));
            var color=Color.FromArgb(255,Color.FromArgb(m.color));
            if(m.kind=="text"){
                using(var font=new Font("Segoe UI",width,FontStyle.Bold,GraphicsUnit.Pixel))
                using(var brush=new SolidBrush(color)){
                    var size=g.MeasureString(m.text,font);
                    float pad=width*.3f;
                    g.FillRectangle(brush,p[0].X,p[0].Y,size.Width+2*pad,size.Height+pad);
                    g.DrawString(m.text,font,Brushes.White,p[0].X+pad,p[0].Y+pad/2);
                }
                continue;
            }
            using(var pen=new Pen(color,width)){
                pen.LineJoin=LineJoin.Round;
                pen.StartCap=pen.EndCap=LineCap.Round;
                float x=Math.Min(p[0].X,p[1].X),y=Math.Min(p[0].Y,p[1].Y);
                float a=Math.Abs(p[0].X-p[1].X),b=Math.Abs(p[0].Y-p[1].Y);
                switch(m.kind){
                    case "rect": g.DrawRectangle(pen,x,y,a,b);break;
                    case "oval": g.DrawEllipse(pen,x,y,a,b);break;
                    case "arrow":
                        using(var cap=new AdjustableArrowCap(4,4)) { pen.CustomEndCap=cap; g.DrawLines(pen,p); }
                        break;
                    default: g.DrawLines(pen,p);break;
                }
            }
        }
    }

    static byte[] Png(Bitmap source,Rectangle region,int edge,Render job=null){
        var scale=edge==0?1:Math.Min(1,(double)edge/Math.Max(region.Width,region.Height));
        int w=Math.Max(1,(int)Math.Round(region.Width*scale)), h=Math.Max(1,(int)Math.Round(region.Height*scale));
        using(var bitmap=new Bitmap(w,h,PixelFormat.Format32bppArgb))
        using(var data=new MemoryStream()){
            using(var g=Graphics.FromImage(bitmap)){
                g.InterpolationMode=InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode=PixelOffsetMode.Half;
                using(var attrs=new ImageAttributes()){
                    attrs.SetWrapMode(WrapMode.TileFlipXY);
                    g.DrawImage(source,new Rectangle(0,0,w,h),region.Left,region.Top,region.Width,region.Height,GraphicsUnit.Pixel,attrs);
                }
                if(job!=null){
                    g.TranslateTransform(-region.Left,-region.Top);
                    job.Draw(g,source.Width,source.Height);
                }
            }
            bitmap.Save(data,ImageFormat.Png);
            return data.ToArray();
        }
    }
    static bool Equal(Bitmap a,Bitmap b){
        if(a.Size!=b.Size)return false;
        var rect=new Rectangle(Point.Empty,a.Size);
        var x=a.LockBits(rect,ImageLockMode.ReadOnly,PixelFormat.Format32bppArgb);
        var y=b.LockBits(rect,ImageLockMode.ReadOnly,PixelFormat.Format32bppArgb);
        try{
            var row=new int[a.Width];
            var other=new int[a.Width];
            for(int n=0;n<a.Height;n++){
                Marshal.Copy(x.Scan0+n*x.Stride,row,0,row.Length);
                Marshal.Copy(y.Scan0+n*y.Stride,other,0,row.Length);
                if(!row.SequenceEqual(other))return false;
            }
            return true;
        }finally{a.UnlockBits(x);b.UnlockBits(y);}
    }

    class Overlay : Form {
        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h,out uint pid);
        [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h,uint flag);
        [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h,int key,out Rectangle rect,int size);
        [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h,IntPtr after,int x,int y,int w,int height,uint flags);
        readonly Render job;
        readonly IntPtr target;
        readonly uint pid;
        readonly System.Windows.Forms.Timer timer=new System.Windows.Forms.Timer{Interval=150};
        public Overlay(Render j){
            job=j;
            target=new IntPtr(j.window);
            GetWindowThreadProcessId(target,out pid);
            FormBorderStyle=FormBorderStyle.None;
            ShowInTaskbar=false;
            BackColor=TransparencyKey=Color.FromArgb(1,2,3);
            StartPosition=FormStartPosition.Manual;
            DoubleBuffered=true;
            ResizeRedraw=true;
            timer.Tick+=(s,e)=>Follow();
        }
        protected override bool ShowWithoutActivation {get{return true;}}
        protected override CreateParams CreateParams {
            get { var p=base.CreateParams; p.ExStyle|=0x080800A0;return p; } // noactivate, layered, tool, transparent
        }
        protected override void OnPaint(PaintEventArgs e){job.Draw(e.Graphics,Width,Height);}
        void Follow(){
            uint actual;
            Rectangle r;
            if(GetWindowThreadProcessId(target,out actual)==0||actual!=pid||DwmGetWindowAttribute(target,9,out r,16)!=0){
                Close();return;
            }
            if(!IsWindowVisible(target)||IsIconic(target)){Hide();return;}
            var above=GetWindow(target,3);
            if(above==Handle)above=GetWindow(Handle,3);
            SetWindowPos(Handle,above,r.X,r.Y,r.Width-r.X,r.Height-r.Y,0x10|0x40);
        }
        protected override void OnShown(EventArgs e){
            base.OnShown(e);Follow();timer.Start();
            Console.WriteLine("ready");Console.Out.Flush();
            new Thread(()=>{Console.ReadLine();if(!IsDisposed)BeginInvoke(new Action(Close));}){IsBackground=true}.Start();
        }
    }
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr context);
    [STAThread] static int Main(string[] args){
        try{
            CultureInfo.CurrentCulture=CultureInfo.InvariantCulture;
            var job=args.Length==1?new JavaScriptSerializer().Deserialize<Render>(File.ReadAllText(args[0])):null;
            if(job!=null && job.window!=0){
                SetProcessDpiAwarenessContext(new IntPtr(-4));
                Application.Run(new Overlay(job));return 0;
            }
            using(var data=new MemoryStream()){
                Console.OpenStandardInput().CopyTo(data);
                data.Position=0;
                if(args.Length==2 && args[0]=="equal"){
                    int n=int.Parse(args[1]);
                    using(var a=new Bitmap(new MemoryStream(data.GetBuffer(),0,n)))
                    using(var b=new Bitmap(new MemoryStream(data.GetBuffer(),n,(int)data.Length-n)))
                        Console.WriteLine(Equal(a,b)?1:0);
                    return 0;
                }
                using(var input=new Bitmap(data)){
                    int w=input.Width,h=input.Height;
                    var output=Console.OpenStandardOutput();
                    byte[] bytes;
                    if(job!=null){
                        bytes=Png(input,Clip(job.crop,w,h),0,job);
                    }else{
                        var c=args.Select(double.Parse).ToArray();
                        c[2]+=c[0];c[3]+=c[1];
                        var rect=Clip(c,w,h);
                        var overview=Png(input,new Rectangle(0,0,w,h),512);
                        bytes=Png(input,rect,(int)c[4]);
                        Console.WriteLine("[{0},{1},{2},{3},{4}]",rect.X,rect.Y,rect.Width,rect.Height,overview.Length);
                        Console.Out.Flush();
                        output.Write(overview,0,overview.Length);
                    }
                    output.Write(bytes,0,bytes.Length);
                }
            }
            return 0;
        }catch(Exception e){Console.Error.WriteLine(e.Message);return 1;}
    }
}
