# Runs on this computer in Windows PowerShell and talks to the server with PowerShell remoting.
# Everything it needs comes on standard input, because others can read a command line.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
function Read-Text {
    [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String([Console]::In.ReadLine()))
}
function Write-Problem($problem) {
    $id = "$($problem.FullyQualifiedErrorId)".Split(',')[0].Replace(' ', '')
    $text = "$($problem.Exception.Message)" -replace '\s+', ' '
    "nexdesk:problem $id. $([int]$problem.Exception.ErrorCode) $text"
}
$job, $ports, $server, $user = (Read-Text), (Read-Text), (Read-Text), (Read-Text)
$password = New-Object Security.SecureString
(Read-Text).ToCharArray() | ForEach-Object { $password.AppendChar($_) }
$login = New-Object Management.Automation.PSCredential $user, $password
$patience = New-PSSessionOption -OpenTimeout 30000 -NoMachineProfile

$session = $null
$problem = $null
foreach ($port in $ports.Split(' ')) {
    try {
        $session = New-PSSession -ComputerName $server -Port $port -UseSSL:($port -eq '5986') -Credential $login -SessionOption $patience
        break
    } catch {
        if (!$problem -or "$($_.FullyQualifiedErrorId)" -notlike 'CannotConnect,*') { $problem = $_ }
        # Only these two come before the password is used, which must never be tried twice.
        if ("$($_.FullyQualifiedErrorId)" -notmatch '^(ServerNotTrusted|CannotConnect),') { break }
    }
}
if (!$session) {
    Write-Problem $problem
    exit
}
'nexdesk:start'
try {
    if ($job -eq 'check') {
        $found = Invoke-Command -Session $session {
            $ErrorActionPreference = 'Stop'
            # With the source of updates that the server is set up to use.
            $search = (New-Object -ComObject Microsoft.Update.Session).CreateUpdateSearcher()
            $result = $search.Search('IsInstalled=0 and IsHidden=0')
            if ($result.ResultCode -ne 2) { throw "Windows Update: $($result.ResultCode)" }
            # The others are optional, and Windows does not install them by itself.
            @($result.Updates | Where-Object { !$_.BrowseOnly }).Count
            $key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion'
            [int]((Test-Path "$key\WindowsUpdate\Auto Update\RebootRequired") -or (Test-Path "$key\Component Based Servicing\RebootPending"))
        }
        "nexdesk:state $($found[0]) $($found[1]) 0"
    } else {
        Invoke-Command -Session $session -ArgumentList $(if ($job -eq 'restart') { '/r' } else { '/s' }) {
            param($how)
            $said = cmd.exe /c "shutdown.exe $how /t 5 2>&1"
            if ($LASTEXITCODE -ne 0) { throw "$said" }
        }
        'nexdesk:sent'
    }
} catch {
    Write-Problem $_
} finally {
    Remove-PSSession $session -ErrorAction SilentlyContinue
}
