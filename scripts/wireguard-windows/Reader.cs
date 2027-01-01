// A Windows-only adapter for Hydra's existing --cli contract. The service
// owns the interface and executable path. The client never supplies wg args.
using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;

sealed class Reader : ServiceBase
{
    const string Name = "HydraWireGuardReader";
    const int MaxBytes = 4000000; // Same stdout limit as Hydra's WireGuard adapter.
    // Generic write also requests CreateNewInstance. Use the same narrow
    // rights for both the client's open request and the service ACL.
    const PipeAccessRights ClientRights = PipeAccessRights.ReadWrite | PipeAccessRights.Synchronize;
    static readonly SecurityIdentifier SystemSid = new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null);
    readonly string tunnel;
    readonly SecurityIdentifier user;
    readonly PipeSecurity acl = new PipeSecurity();
    readonly ManualResetEvent stop = new ManualResetEvent(false);
    readonly Thread[] listeners = new Thread[2]; // Allow a hub and worker to query concurrently.

    static bool ValidName(string name)
    {
        return Regex.IsMatch(name, @"\A[A-Za-z0-9][A-Za-z0-9._-]{0,62}\z") &&
            !name.Equals("all", StringComparison.OrdinalIgnoreCase) &&
            !name.Equals("interfaces", StringComparison.OrdinalIgnoreCase);
    }

    public static int Main(string[] args)
    {
        if (args.Length != 3 || !ValidName(args[1])) return 1;
        if (args[0] == "service")
        {
            Run(new Reader(args[1], new SecurityIdentifier(args[2])));
            return 0;
        }
        if (args[0] != "show" || (args[2] != "public-key" && args[2] != "allowed-ips")) return 1;
        try
        {
            using (var client = new NamedPipeClientStream(".", Name, ClientRights,
                PipeOptions.Asynchronous, TokenImpersonationLevel.Identification, HandleInheritability.None))
            {
                client.Connect(1000);
                // A process that creates the same pipe while the service is
                // stopped must never be able to supply Hydra's identity data.
                if (!SystemSid.Equals(client.GetAccessControl().GetOwner(typeof(SecurityIdentifier)))) return 1;
                byte[] request = Encoding.ASCII.GetBytes(String.Join(" ", args) + "\n");
                var response = Exchange(client, request);
                if (!response.Wait(2500) || response.Result == null) return 1;
                byte[] bytes = response.Result;
                Console.OpenStandardOutput().Write(bytes, 0, bytes.Length);
                return 0;
            }
        }
        catch (Exception) { return 1; } // No partial output or cached fallback.
    }

    static async Task<byte[]> Exchange(Stream pipe, byte[] request)
    {
        await pipe.WriteAsync(request, 0, request.Length);
        byte[] header = await ReadExactly(pipe, 4);
        int length = BitConverter.ToInt32(header, 0);
        if (length < 0 || length > MaxBytes) return null;
        return await ReadExactly(pipe, length);
    }

    static async Task<byte[]> ReadExactly(Stream input, int size)
    {
        byte[] bytes = new byte[size];
        for (int used = 0; used < size; )
        {
            int n = await input.ReadAsync(bytes, used, size - used);
            if (n == 0) throw new EndOfStreamException();
            used += n;
        }
        return bytes;
    }

    Reader(string name, SecurityIdentifier account)
    {
        ServiceName = Name;
        tunnel = name;
        user = account;
        acl.SetAccessRuleProtection(true, false);
        acl.SetOwner(SystemSid);
        acl.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.NetworkSid, null),
            PipeAccessRights.FullControl, AccessControlType.Deny));
        acl.AddAccessRule(new PipeAccessRule(SystemSid, PipeAccessRights.FullControl, AccessControlType.Allow));
        acl.AddAccessRule(new PipeAccessRule(user, ClientRights, AccessControlType.Allow));
    }

    NamedPipeServerStream OpenPipe()
    {
        var pipe = new NamedPipeServerStream(Name, PipeDirection.InOut, 4, PipeTransmissionMode.Byte,
            PipeOptions.Asynchronous, 128, 65536, acl);
        try
        {
            if (!SystemSid.Equals(pipe.GetAccessControl().GetOwner(typeof(SecurityIdentifier))))
                throw new UnauthorizedAccessException("Unexpected pipe owner");
            return pipe;
        }
        catch { pipe.Dispose(); throw; }
    }

    protected override void OnStart(string[] args)
    {
        for (int i = 0; i < listeners.Length; i++)
        {
            var pipe = OpenPipe();
            listeners[i] = new Thread(() => Serve(pipe)) { IsBackground = true };
            listeners[i].Start();
        }
    }

    protected override void OnStop()
    {
        stop.Set();
        foreach (var thread in listeners) thread.Join(3500);
    }

    void Serve(NamedPipeServerStream pipe)
    {
        while (true)
        {
            using (var current = pipe)
            {
                try
                {
                    var ready = current.WaitForConnectionAsync();
                    using (var signal = ((IAsyncResult)ready).AsyncWaitHandle)
                        if (WaitHandle.WaitAny(new[] { stop, signal }) == 0) return;
                    ready.GetAwaiter().GetResult();
                    Respond(current);
                }
                catch (Exception) { /* Drop a failed or disconnected client. */ }
                // Keep ownership of the pipe name throughout the handover.
                while (true)
                {
                    if (stop.WaitOne(0)) return;
                    try { pipe = OpenPipe(); break; }
                    catch (Exception) { if (stop.WaitOne(250)) return; }
                }
            }
        }
    }

    void Respond(NamedPipeServerStream pipe)
    {
        var request = ReadRequest(pipe);
        if (request == null) return;
        bool matches = false;
        pipe.RunAsClient(() => {
            using (var client = WindowsIdentity.GetCurrent(true))
                matches = client != null && user.Equals(client.User);
        });
        byte[] body = null;
        if (matches && request == "show " + tunnel + " public-key") body = Query("public-key");
        if (matches && request == "show " + tunnel + " allowed-ips") body = Query("allowed-ips");
        byte[] header = body == null ? Encoding.ASCII.GetBytes("ERR\n") : BitConverter.GetBytes(body.Length);
        if (pipe.WriteAsync(header, 0, header.Length).Wait(500) && body != null)
            pipe.WriteAsync(body, 0, body.Length).Wait(1000);
    }

    static string ReadRequest(Stream pipe)
    {
        var buf = new byte[96];
        var timer = Stopwatch.StartNew();
        int count = 0;
        while (count < buf.Length)
        {
            int left = 1000 - (int)timer.ElapsedMilliseconds;
            if (left <= 0) return null;
            var read = pipe.ReadAsync(buf, count, buf.Length - count);
            if (!read.Wait(left) || read.Result == 0) return null;
            count += read.Result;
            if (buf[count - 1] == '\n') return Encoding.ASCII.GetString(buf, 0, count - 1);
        }
        return null;
    }

    static async Task<byte[]> ReadOutput(Stream input)
    {
        using (var bytes = new MemoryStream())
        {
            var buffer = new byte[8192];
            int n;
            while ((n = await input.ReadAsync(buffer, 0, buffer.Length)) != 0)
            {
                if (bytes.Length + n > MaxBytes) return null;
                bytes.Write(buffer, 0, n);
            }
            return bytes.ToArray();
        }
    }

    byte[] Query(string field)
    {
        string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
            @"WireGuard\wg.exe");
        using (var proc = Process.Start(new ProcessStartInfo(path, "show " + tunnel + " " + field) {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true
        }))
        {
            var output = ReadOutput(proc.StandardOutput.BaseStream);
            if (!proc.WaitForExit(1500))
            {
                try { proc.Kill(); proc.WaitForExit(250); }
                catch (InvalidOperationException) { /* Already exited. */ }
                return null;
            }
            return proc.ExitCode == 0 && output.Wait(250) ? output.Result : null;
        }
    }
}
