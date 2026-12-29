# The same for PowerShell, which can't be opened with a file: it makes the two pipes, and the harness opens them.
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Console]::InputEncoding = $OutputEncoding = New-Object Text.UTF8Encoding $false
Remove-Module PSReadLine -ErrorAction SilentlyContinue
$global:__misanWay = $env:MISAN_TERMINAL_WAY
Remove-Item Env:MISAN_TERMINAL_WAY
$global:__misanIn = New-Object IO.Pipes.NamedPipeServerStream ("$__misanWay-in", [IO.Pipes.PipeDirection]::In, 1)
$global:__misanOut = New-Object IO.Pipes.NamedPipeServerStream ("$__misanWay-out", [IO.Pipes.PipeDirection]::Out, 1)
$__misanIn.WaitForConnection()
$__misanOut.WaitForConnection()
$global:__misanLines = New-Object IO.StreamReader $__misanIn
$global:__misanStatus = 0
while ($true) {
    $__misanBytes = [Text.Encoding]::UTF8.GetBytes("idle $__misanStatus $((Get-Location).ProviderPath)`0")
    $__misanOut.Write($__misanBytes, 0, $__misanBytes.Length)
    $__misanOut.Flush()
    $__misanLine = $__misanLines.ReadLine()
    if ($null -eq $__misanLine) { exit }
    # What a program left unread is for nothing that comes now.
    try { while ([Console]::KeyAvailable) { [void][Console]::ReadKey($true) } } catch { }
    $global:LASTEXITCODE = 0
    $__misanGood = $true
    try {
        Invoke-Expression ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($__misanLine)))
        $__misanGood = $?
    } catch {
        $__misanGood = $false
        Write-Host ($_ | Out-String)
    }
    $__misanStatus = if ($LASTEXITCODE) { $LASTEXITCODE } elseif ($__misanGood) { 0 } else { 1 }
}
