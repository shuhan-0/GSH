# Explicit foreground actions for a known GSH window. Never run from MCP.
[CmdletBinding(DefaultParameterSetName='Focus')]
param(
    [Parameter(Mandatory)][long]$Window,
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory,ParameterSetName='Focus')][switch]$Focus,
    [Parameter(Mandatory,ParameterSetName='Drop')][string[]]$Drop,
    [Parameter(Mandatory,ParameterSetName='Drop')][ValidateRange(0,1000)][int]$X,
    [Parameter(Mandatory,ParameterSetName='Drop')][ValidateRange(0,1000)][int]$Y
)
$ErrorActionPreference='Stop'
if ($PSVersionTable.PSEdition -ne 'Desktop' -or [Threading.Thread]::CurrentThread.ApartmentState -ne 'STA') {
    throw 'Use Windows PowerShell 5.1 with -STA'
}
if (-not ('GshForeground' -as [type])) {
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Drawing;
using System.Windows.Forms;

public static class GshForeground {
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr w);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr w,IntPtr after,int x,int y,int width,int height,uint flags);
    [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr w,int index);
    [DllImport("user32.dll")] static extern IntPtr SendMessageTimeout(IntPtr w,uint msg,IntPtr wp,IntPtr lp,uint flags,uint timeout,out IntPtr result);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags,uint x,uint y,uint data,UIntPtr extra);
    [DllImport("user32.dll")] static extern int GetWindowThreadProcessId(IntPtr w, out int pid);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr w, out Rect r);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr w, int mode);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point p);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr mode);
    [DllImport("user32.dll")] static extern bool PostThreadMessage(uint tid,uint msg,IntPtr wp,IntPtr lp);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("shell32.dll", CharSet=CharSet.Unicode)] static extern int SHParseDisplayName(string file,IntPtr ctx,out IntPtr id,uint attrs,IntPtr output);
    [DllImport("shell32.dll")] static extern int SHCreateShellItemArrayFromIDLists(uint count,IntPtr[] children,out IShellItemArray items);
    [ComImport, Guid("b63ea76d-1f85-456f-a19c-48159efa858b"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellItemArray {
        void BindToHandler(IntPtr ctx,ref Guid handler,ref Guid iid,out IntPtr data);
    }
    [DllImport("ole32.dll")] static extern int DoDragDrop(IntPtr data, IDropSource source, int allowed, out int effect);
    static IntPtr FileData(string[] files) {
        IntPtr[] ids=new IntPtr[files.Length];
        try {
            for(int i=0;i<ids.Length;i++)Marshal.ThrowExceptionForHR(SHParseDisplayName(files[i],IntPtr.Zero,out ids[i],0,IntPtr.Zero));
            var iid=new Guid("0000010E-0000-0000-C000-000000000046");
            IntPtr data;
            IShellItemArray items;
            Marshal.ThrowExceptionForHR(SHCreateShellItemArrayFromIDLists((uint)ids.Length,ids,out items));
            Guid handler=new Guid("b8c0bd9f-ed24-455c-83e6-d5390c4fe8c4");
            items.BindToHandler(IntPtr.Zero,ref handler,ref iid,out data);
            Marshal.ReleaseComObject(items);
            return data;
        } finally {foreach(IntPtr id in ids) if(id!=IntPtr.Zero) Marshal.FreeCoTaskMem(id);}
    }
    [ComVisible(true),Guid("00000121-0000-0000-C000-000000000046"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IDropSource {
        [PreserveSig] int QueryContinueDrag([MarshalAs(UnmanagedType.Bool)]bool escape,int keys);
        [PreserveSig] int GiveFeedback(int effect);
    }
    [ComVisible(true),ClassInterface(ClassInterfaceType.None)]
    public class Source : IDropSource {
        public Point target;
        public IntPtr window;
        public System.Diagnostics.Stopwatch timer=System.Diagnostics.Stopwatch.StartNew();
        public int QueryContinueDrag(bool escape,int keys) {
            if(escape||timer.ElapsedMilliseconds>2500||GetForegroundWindow()!=window||
               Cursor.Position!=target||GetAncestor(WindowFromPoint(target),2)!=window||(keys&0x13)!=0)return 0x40101;
            return timer.ElapsedMilliseconds>850?0x40100:0;
        }
        public int GiveFeedback(int effect) {return 0x40102;}
    }
    struct Rect {public int left,top,right,bottom;}
    static void Check(IntPtr w, int pid) {
        int owner;
        if (w==IntPtr.Zero || pid<=0 || GetWindowThreadProcessId(w,out owner)==0 || owner!=pid)
            throw new Exception("source_changed");
    }
    public static void Focus(IntPtr w, int pid) {
        Check(w,pid);
        if (GetForegroundWindow()!=w) SetForegroundWindow(w);
        for(int i=0;i<20 && GetForegroundWindow()!=w;i++) System.Threading.Thread.Sleep(15);
        if (GetForegroundWindow()==w) return;
        // A foreground-only user operation. Only a visible native title bar
        // (HTCAPTION) can be clicked. Never send a click to client content.
        IntPtr dpi=SetThreadDpiAwarenessContext(new IntPtr(-4));
        bool raised=false;
        try {
            Rect r;
            if(!GetWindowRect(w,out r)||Control.MouseButtons!=MouseButtons.None)throw new Exception("foreground_denied");
            if((GetWindowLong(w,-20)&8)==0)raised=SetWindowPos(w,new IntPtr(-1),0,0,0,0,0x13);
            System.Threading.Thread.Sleep(150);
            var prev=Cursor.Position;
            foreach(int offset in new int[]{19,23,27}) {
                Point pt=new Point((r.left*2+r.right*3)/5,r.top+offset);
                IntPtr hit;
                if(GetAncestor(WindowFromPoint(pt),2)!=w)continue;
                if(SendMessageTimeout(w,0x84,IntPtr.Zero,new IntPtr((pt.Y<<16)|(pt.X&65535)),2,250,out hit)==IntPtr.Zero||hit.ToInt32()!=2)continue;
                Check(w,pid);
                Cursor.Position=pt;
                try {
                    if(Cursor.Position!=pt||GetAncestor(WindowFromPoint(pt),2)!=w||Control.MouseButtons!=MouseButtons.None)break;
                    mouse_event(2,0,0,0,UIntPtr.Zero);
                    try {System.Threading.Thread.Sleep(55);}
                    finally {mouse_event(4,0,0,0,UIntPtr.Zero);}
                    System.Threading.Thread.Sleep(160);
                } finally {if(Cursor.Position==pt)Cursor.Position=prev;}
                break;
            }
        } finally {
            if(raised)SetWindowPos(w,new IntPtr(-2),0,0,0,0,0x13);
            if(GetForegroundWindow()!=w)SetForegroundWindow(w);
            if(dpi!=IntPtr.Zero)SetThreadDpiAwarenessContext(dpi);
        }
        if(GetForegroundWindow()!=w) throw new Exception("foreground_denied");
    }
    public static string Drop(IntPtr w,int pid,string[] files,int x,int y) {
        Check(w,pid);
        if(GetForegroundWindow()!=w || Control.MouseButtons!=MouseButtons.None)
            throw new Exception("foreground_required");
        IntPtr dpi=SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            Rect r;
            if(!GetWindowRect(w,out r))throw new Exception("window_unavailable");
            Point target=new Point(r.left+(r.right-r.left-1)*x/1000,r.top+(r.bottom-r.top-1)*y/1000);
            if(GetAncestor(WindowFromPoint(target),2)!=w)throw new Exception("occluded");
            Point prev=Cursor.Position;
            Application.OleRequired();
            IntPtr data=FileData(files);
            Source source=new Source {target=target,window=w};
            Cursor.Position=target;
            uint thread=GetCurrentThreadId();
            IntPtr position=new IntPtr((target.Y<<16)|(target.X&65535));
            using(var pulse=new System.Threading.Timer(o=>{
                PostThreadMessage(thread,0x200,IntPtr.Zero,position);
            },null,40,40))
            try {
                int effect;
                int hr=DoDragDrop(data,source,1,out effect);
                pulse.Change(-1,-1);
                Marshal.ThrowExceptionForHR(hr);
                if(hr!=0x40100 || (effect&1)==0)throw new Exception("drop_unconfirmed");
                return "copy_dispatched";
            } finally {if(Cursor.Position==target)Cursor.Position=prev;Marshal.Release(data);}
        } finally {if(dpi!=IntPtr.Zero)SetThreadDpiAwarenessContext(dpi);}
    }
}
'@
}
if ($Focus) {
    [GshForeground]::Focus([IntPtr]$Window,$ProcessId)
    return
}
$files=[string[]]@(foreach ($path in $Drop) {
    $item=Get-Item -LiteralPath $path -Force
    if ($item.PSProvider.Name -ne 'FileSystem' -or $item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Supply ordinary files or directories'
    }
    $item.FullName
})
if (!$files.Count) {throw 'No files'}
[GshForeground]::Drop([IntPtr]$Window,$ProcessId,$files,$X,$Y)
