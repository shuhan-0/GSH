// A separate, nonactivating receiver. Only the test build contains this code.
using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;
#if WEBVIEW
using Microsoft.Web.WebView2.WinForms;
using System.IO;
using System.Reflection;
#endif

class Receiver : Form {
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr hwnd,IntPtr after,int x,int y,int w,int h,uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    protected override bool ShowWithoutActivation { get { return true; } }
    protected override CreateParams CreateParams {
        get { var p=base.CreateParams; p.ExStyle |= 0x08000000; return p; } // WS_EX_NOACTIVATE
    }
    readonly TextBox field = new TextBox { Bounds=new Rectangle(120,258,400,35), AccessibleName="Input", Font=new Font("Segoe UI",14) };
    readonly Button button = new Button { Bounds=new Rectangle(70,400,180,45), Text="Confirm test" };
    readonly CheckBox option = new CheckBox { Bounds=new Rectangle(120,315,200,32), Text="Include option" };
    readonly ListBox list = new ListBox { Bounds=new Rectangle(570,160,180,160), AccessibleName="Rows" };
    readonly Panel indicator = new Panel {Bounds=new Rectangle(500,50,120,70),BackColor=Color.Navy};
    readonly Label result = new Label {Bounds=new Rectangle(280,400,380,45), Text="waiting"};
    delegate void WinEvent(IntPtr hook,uint evt,IntPtr hwnd,int obj,int child,uint thread,uint time);
    [DllImport("user32.dll")] static extern IntPtr SetWinEventHook(uint from,uint to,IntPtr mod,WinEvent callback,uint process,uint thread,uint flags);
    [DllImport("user32.dll")] static extern bool UnhookWinEvent(IntPtr hook);
    WinEvent callback;
    bool active, foreground;
    int doubles, tabs;
    string lastKey = "";
    bool traceInput;
    RichTextBox rich;
    readonly System.Collections.Generic.List<string> trace = new System.Collections.Generic.List<string>();
    protected override void WndProc(ref Message msg){
        if(traceInput && ((msg.Msg>=0x200 && msg.Msg<=0x20e) || msg.Msg==0x2a1 || msg.Msg==0x2a3 ||
                          msg.Msg==0x100 || msg.Msg==0x101)){
            long w=msg.WParam.ToInt64(), p=msg.LParam.ToInt64();
            trace.Add(String.Format("[{0},{1},{2},{3},{4}]",msg.Msg,w&65535,(short)(w>>16),(short)p,(short)(p>>16)));
            // Consume only the dedicated test surface's messages. Do not
            // trigger activation, navigation, or a context menu in the test.
            msg.Result=IntPtr.Zero;
            return;
        }
        base.WndProc(ref msg);
    }
    int presses, moves, wheel, changes, canvasClicks;
#if REALTIME
    // WinForms can focus a Button on synthetic WM_LBUTTONDOWN even when
    // the parent is WS_EX_NOACTIVATE. Only accept accessibility invocation
    // here. A fallback to raw mouse messages must fail the score, not focus.
    sealed class BackgroundButton : Button {
        protected override void WndProc(ref Message m) {
            if (m.Msg == 0x201 || m.Msg == 0x202 || m.Msg == 0x203) return;
            base.WndProc(ref m);
        }
    }
    int target=-1, correct;
    string history="";
    // Reproduce a failed sequence without exposing future targets to the
    // engine. Normal trials still use independent random draws.
    static Random ChallengeRandom() {
        int seed;
        return int.TryParse(Environment.GetEnvironmentVariable("GSH_FIXTURE_SEED"),out seed)
            ? new Random(seed) : new Random();
    }
    readonly Random random = ChallengeRandom();
    void SetupChallenge(){
        Controls.Clear();
        indicator.Bounds=new Rectangle(120,38,560,308);
        indicator.BackColor=Color.White;
        var start=new BackgroundButton{Text="Start",Bounds=new Rectangle(290,190,220,90),Font=new Font("Segoe UI",21)};
        var choices=new Button[4];
        string[] names={"Red","Blue","Green","Yellow"};
        var colors=new[]{Color.Red,Color.Blue,Color.LimeGreen,Color.Yellow};
        Controls.AddRange(new Control[]{start,indicator});
        for(int i=0;i<4;i++){
            int choice=i;
            var item=new BackgroundButton{Text=names[i],Bounds=new Rectangle(25+190*i,384,175,74),Font=new Font("Segoe UI",19),Visible=false};
            choices[i]=item;
            Controls.Add(item);
            item.Click+=(s,e)=>{
                presses++;
                history+=(char)('A'+target);
                if(choice==target)correct++;
                if(presses>=5){
                    foreach(var b in choices)b.Visible=false;
                    indicator.Visible=false;
                    Controls.Add(new Label{Bounds=new Rectangle(290,165,300,120),Text="Finished",Font=new Font("Segoe UI",26)});
                }else{
                    // The next color and its pixels don't exist before the click.
                    target=(target+1+random.Next(3))%4;
                    indicator.BackColor=colors[target];
                }
            };
        }
        start.Click+=(s,e)=>{
            start.Visible=false;
            presses++;
            target=random.Next(4);
            indicator.BackColor=colors[target];
            foreach(var b in choices)b.Visible=true;
        };
    }
#endif
    Receiver(){
        Text="GSH background receiver";
        FormBorderStyle=FormBorderStyle.None;
        StartPosition=FormStartPosition.Manual;
        Bounds=new Rectangle(40,40,800,500);
        ShowInTaskbar=false;
        BackColor=Color.White;
        for(int i=0;i<120;i++)list.Items.Add("Item "+i);
        Controls.AddRange(new Control[]{field,button,indicator,result,option,list});
        option.CheckedChanged+=(s,e)=>changes++;
        button.Click+=(s,e)=>{result.Text="DONE "+field.Text;presses++;};
        field.KeyDown+=(s,e)=>lastKey=e.KeyCode.ToString();
        indicator.MouseDown+=(s,e)=>{
            if(e.Button==MouseButtons.Left && e.Clicks==2)doubles++;
            if(e.Button==MouseButtons.Left){canvasClicks++;indicator.BackColor=Color.Orange;}
        };
        MouseWheel+=(s,e)=>wheel+=e.Delta;
        MouseMove+=(s,e)=>{if(e.Button==MouseButtons.Left)moves++;};
        // WM_ACTIVATE can be local to the receiver's input queue. Track
        // EVENT_SYSTEM_FOREGROUND for our own process separately.
        Activated+=(s,e)=>{active=true;foreground|=GetForegroundWindow()==Handle;};
        callback=(hook,evt,h,obj,child,thread,time)=>foreground=true;
        var observer=SetWinEventHook(3,3,IntPtr.Zero,callback,(uint)System.Diagnostics.Process.GetCurrentProcess().Id,0,0);
        if(observer==IntPtr.Zero)throw new Exception("foreground observer unavailable");
        FormClosed+=(s,e)=>UnhookWinEvent(observer);
#if REALTIME
        SetupChallenge();
#endif
#if WEBVIEW
        ShowInTaskbar=Environment.GetEnvironmentVariable("GSH_TEST_TASKBAR")=="1";
        Controls.Clear();
        var view = new WebView2 {Dock=DockStyle.Fill};
        view.CreationProperties = new CoreWebView2CreationProperties {
            UserDataFolder=Path.GetFullPath("build/webview-test-profile")
        };
        Controls.Add(view);
        view.NavigationCompleted+=(s,e)=>{
            if (!e.IsSuccess) throw new Exception(e.WebErrorStatus.ToString());
            Console.WriteLine(Handle.ToInt64());
            new Thread(ReadCommands){IsBackground=true}.Start();
        };
        Shown+=async (s,e)=>{
            SetWindowPos(Handle,new IntPtr(1),0,0,0,0,0x13);
            await view.EnsureCoreWebView2Async(null);
            view.NavigateToString(File.ReadAllText("DSH/visual-context/fixture.html") +
                "<table style='position:absolute;top:46%;left:32%'><tr><th>Name</th><th>Size</th></tr>" +
                "<tr><td>one</td><td>31MB</td></tr><tr><td>two</td><td>42MB</td></tr></table>");
        };
#else
        Shown+=(s,e)=>{
            SetWindowPos(Handle,new IntPtr(1),0,0,0,0,0x13);
            Console.WriteLine(Handle.ToInt64());
            new Thread(ReadCommands){IsBackground=true}.Start();
        };
#endif
    }
    protected override bool ProcessCmdKey(ref Message msg, Keys keyData){
        if(keyData==Keys.Tab){tabs++;return true;} // Deliberately keep focus unchanged.
        return base.ProcessCmdKey(ref msg,keyData);
    }
    void ReadCommands(){
        for(;;){
            var command=Console.ReadLine();
            if(command==null){BeginInvoke(new Action(Close));return;}
            Invoke(new Action(()=>{
                foreground |= GetForegroundWindow()==Handle;
                switch(command){
                    case "trace": traceInput=true;trace.Clear();Console.WriteLine("ready");break;
                    case "editors":
                        rich=new RichTextBox {Bounds=new Rectangle(120,205,400,38),Multiline=false,TabStop=true,TabIndex=1};
                        foreach(Control control in Controls) control.TabStop=false;
                        field.TabStop=true;field.TabIndex=0;
                        Controls.Add(rich);
                        Controls.SetChildIndex(rich,1);
                        Controls.SetChildIndex(field,0);
                        Console.WriteLine("ready");break;
                    case "rich": Console.WriteLine(rich.Text);break;
                    case "richSelection": Console.WriteLine(rich.SelectedText);break;
                    case "longField":
                        field.MaxLength=100000;
                        field.Text=new string('a',70000);
                        field.Select(70000,0);
                        Console.WriteLine("ready");break;
                    case "maskedField":
                        field.PasswordChar='*';
                        field.Text="1234";
                        field.Select(4,0);
                        Console.WriteLine("ready");break;
                    case "caret": Console.WriteLine(field.SelectionStart);break;
                    case "events": Console.WriteLine("["+String.Join(",",trace)+"]");break;
#if REALTIME
                    case "form":
                        Controls.Clear();
                        Controls.Add(new Label{Text="Input",Font=new Font("Segoe UI",18),Bounds=new Rectangle(120,200,300,48)});
                        Controls.Add(field);
                        Controls.Add(button);
                        Console.WriteLine("form");break;
                    case "pending":
                        Controls.Clear();
                        result.Bounds=new Rectangle(150,150,500,130);
                        result.Font=new Font("Segoe UI",36);
                        result.Text="Loading...";
                        Controls.Add(result);
                        Console.WriteLine("pending");break;
                    case "completeLater":
                        var code=random.Next(1000,10000).ToString();
                        var timer=new System.Windows.Forms.Timer{Interval=650};
                        timer.Tick+=(s,e)=>{timer.Stop();result.Text=code;timer.Dispose();};
                        timer.Start();
                        Console.WriteLine(code);break;
                    case "score": Console.WriteLine(correct);break;
                    case "history": Console.WriteLine(history);break;
#endif
                    case "advance": indicator.BackColor=indicator.BackColor==Color.Navy?Color.Red:Color.Navy; Console.WriteLine("next");break;
                    case "hide": button.Visible=false;Console.WriteLine("hidden");break;
                    case "prompt": button.Visible=true;Console.WriteLine("shown");break;
                    case "resize": Size=new Size(640,400);Console.WriteLine("resized");break;
                    case "grow": Size=new Size(920,560);Console.WriteLine("resized");break;
                    case "truth": Console.WriteLine(result.Text);break;
                    case "changes": Console.WriteLine(changes);break;
                    case "field": Console.WriteLine(field.Text);break;
                    case "interruptText":
                        field.Clear();
                        field.TextChanged+=(s,e)=>field.Enabled=false;
                        Console.WriteLine("ready");break;
                    case "selection": Console.WriteLine(field.SelectedText);break;
                    case "double": Console.WriteLine(doubles);break;
                    case "tab": Console.WriteLine(tabs);break;
                    case "keys": Console.WriteLine(lastKey);break;
                    case "limit": field.MaxLength=3; Console.WriteLine("limited");break;
                    case "canvas": Console.WriteLine(canvasClicks);break;
                    case "row": Console.WriteLine(list.SelectedIndex);break;
                    case "stats": Console.WriteLine("{\"active\":"+(active?"true":"false")+",\"foreground\":"+(foreground?"true":"false")+",\"moves\":"+moves+",\"wheel\":"+wheel+",\"presses\":"+presses+"}");break;
                }
            }));
        }
    }
    [STAThread] static void Main(){
#if WEBVIEW
        var sdk=Environment.GetEnvironmentVariable("WEBVIEW2_SDK");
        AppDomain.CurrentDomain.AssemblyResolve+=(s,e)=>{
            var name=new AssemblyName(e.Name).Name;
            return name=="Microsoft.Web.WebView2.Core" || name=="Microsoft.Web.WebView2.WinForms"
                ?Assembly.LoadFrom(Path.Combine(sdk,name+".dll")):null;
        };
#endif
        SetProcessDpiAwarenessContext(new IntPtr(-4));
        Console.OutputEncoding=new System.Text.UTF8Encoding(false);
        Application.EnableVisualStyles();
        Application.Run(new Receiver());
    }
}
