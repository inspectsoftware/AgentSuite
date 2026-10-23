# The AgentSuite REST API (/v1) end to end from PowerShell (5.1 or 7): open a session, remember,
# search, link, write and read a file with If-Match, create, claim and finish a task, read the
# timeline, tail live events, end the session. The same steps as curl-demo.sh. Needs a running
# agentsuited.
#
#   $env:AGENTSUITE_URL    default: http://<daemon.addr> of the data folder ($env:AGENTSUITE_HOME,
#                          else %APPDATA%\AgentSuite on Windows, ~/.agentsuite elsewhere)
#   $env:AGENTSUITE_TOKEN  default: that folder's daemon.token; an agent token or API key works
#                          too (it needs brain:read, brain:write and files:<project>)
#   $env:PROJECT           default: curl-demo
#
# Every request is printed with its status and the start of its reply; the script stops at the
# first unexpected status. OpenAPI: $AGENTSUITE_URL/v1/openapi.json, interactive docs: /docs.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# The data folder as agentsuited picks it; read only when the URL or token is not given.
function DataFolder {
    if ($env:AGENTSUITE_HOME) { return $env:AGENTSUITE_HOME }
    if ($env:APPDATA) { return Join-Path $env:APPDATA 'AgentSuite' }
    return Join-Path $HOME '.agentsuite'
}
$url = $env:AGENTSUITE_URL
if (-not $url) {
    $addr = Join-Path (DataFolder) 'daemon.addr'
    if (-not (Test-Path $addr)) { throw "no daemon.addr in $(DataFolder): start agentsuited, or set AGENTSUITE_URL" }
    $url = 'http://' + (Get-Content $addr -Raw).Trim()
}
$token = $env:AGENTSUITE_TOKEN
if (-not $token) { $token = (Get-Content (Join-Path (DataFolder) 'daemon.token') -Raw).Trim() }
$project = if ($env:PROJECT) { $env:PROJECT } else { 'curl-demo' }
$script:session = $null

function Step($text) { Write-Output "`n== $text" }

# HttpClient rather than Invoke-WebRequest: the same in PowerShell 5.1 and 7, no exceptions for
# 4xx answers, and replies decoded as UTF-8 (5.1 reads JSON without a charset as Latin-1).
Add-Type -AssemblyName System.Net.Http
$http = New-Object System.Net.Http.HttpClient
$http.Timeout = [TimeSpan]::FromMinutes(1)

# Send METHOD PATH [BODY] [CONTENT-TYPE] [HEADERS]: sets $status, $reply (text) and $json.
function Send($Method, $Path, $Body = $null, $ContentType = 'application/json', $Headers = @{}) {
    $req = New-Object System.Net.Http.HttpRequestMessage (New-Object System.Net.Http.HttpMethod $Method), "$url$Path"
    $req.Headers.Authorization = New-Object System.Net.Http.Headers.AuthenticationHeaderValue 'Bearer', $token
    if ($script:session) { [void]$req.Headers.TryAddWithoutValidation('AgentSuite-Session', $script:session) }
    foreach ($k in $Headers.Keys) { [void]$req.Headers.TryAddWithoutValidation($k, $Headers[$k]) }
    if ($null -ne $Body) {
        $req.Content = New-Object System.Net.Http.ByteArrayContent (, [Text.Encoding]::UTF8.GetBytes($Body))
        $req.Content.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse($ContentType)
    }
    $r = $http.SendAsync($req).Result
    $script:status = [int]$r.StatusCode
    $content = [Text.Encoding]::UTF8.GetString($r.Content.ReadAsByteArrayAsync().Result)
    $script:reply = $content
    $script:json = $null
    try { $script:json = $content | ConvertFrom-Json } catch { }
    $cut = ($content -replace "`r?`n", ' ')
    if ($cut.Length -gt 400) { $cut = $cut.Substring(0, 400) }
    Write-Output "$Method $Path -> $($script:status)`n  $cut"
}

function Expect([int[]]$Codes) {
    if ($Codes -notcontains $script:status) { throw "expected HTTP $($Codes -join ' or '), got $($script:status)" }
}

Step 'Open a session (its id goes in the AgentSuite-Session header from now on)'
$start = @{ agent_name = 'curl-demo'; model = 'powershell'; purpose = 'REST demo'; project = $project }
# An agent token or API key can only be its own agent, so the daemon fills in agent_name.
if ($token -match '^as_(agt|key)_') { $start.Remove('agent_name') }
Send POST /v1/sessions ($start | ConvertTo-Json -Compress)
Expect 201
$script:session = $json.session
Write-Output "  session $($script:session)"

Step 'Remember a fact (a rerun merges into the same memory: 200 instead of 201)'
Send POST /v1/memories '{"text":"The curl demo service listens on port 8080","tags":["demo"]}'
Expect 201, 200

Step 'Search'
Send GET '/v1/brain/search?query=demo%20port&limit=3'
Expect 200

Step 'Link: an entity, then a link from the project to it'
Send POST /v1/entities '{"name":"demo-db","kind":"tool","summary":"The demo database"}'
Expect 201, 200
Send POST /v1/links (@{ from = $project; to = 'demo-db'; rel = 'depends_on' } | ConvertTo-Json -Compress)
Expect 201, 200

Step 'Files: create (201), read (ETag), replace with If-Match, then a stale If-Match is a 409'
$file = "notes/plan-$([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())-$PID.md"
Send PUT "/v1/files/$project/$file" "# Plan`n- ship v1`n" 'text/markdown'
if ($script:status -eq 403 -and $json.detail -match 'Approval (a\d+) waits') {
    # The agent lacks files:<project>, so an approval waits for the human. With daemon.token this
    # script is the human's own program and approves it, as the AgentSuite app would.
    Send POST "/api/approvals/$($Matches[1])/approve"
    Expect 200
    Send PUT "/v1/files/$project/$file" "# Plan`n- ship v1`n" 'text/markdown'
}
Expect 201
Send GET "/v1/files/$project/$file"
Expect 200
$etag = $json.etag
Send PUT "/v1/files/$project/$file" "# Plan`n- ship v1`n- write the docs`n" 'text/markdown' @{ 'If-Match' = "`"$etag`"" }
Expect 200
Send PUT "/v1/files/$project/$file" "# Plan`n- lost update`n" 'text/markdown' @{ 'If-Match' = "`"$etag`"" }
Expect 409
Write-Output "  the problem's fix: $($json.fix)"

Step "Tail live events (task.* of $project) while the task steps run"
$req = New-Object System.Net.Http.HttpRequestMessage 'GET', "$url/v1/events?types=task.created,task.claimed,task.changed&project=$project"
$req.Headers.Authorization = New-Object System.Net.Http.Headers.AuthenticationHeaderValue 'Bearer', $token
# In the session, so an agent token or API key does not open an implicit one for the stream.
[void]$req.Headers.TryAddWithoutValidation('AgentSuite-Session', $script:session)
# Waiting for the headers means the stream is subscribed before the first task step.
$tail = $http.SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).Result
if (-not $tail.IsSuccessStatusCode) { throw "GET /v1/events -> $([int]$tail.StatusCode)" }
$events = New-Object IO.StreamReader $tail.Content.ReadAsStreamAsync().Result

Step 'Tasks: create, claim, finish'
Send POST /v1/tasks '{"title":"Ship the curl demo","priority":2}'
Expect 201
$task = $json.id
Send POST "/v1/tasks/$task/claim" '{"minutes":30}'
Expect 200
Send PATCH "/v1/tasks/$task" '{"status":"done"}'
Expect 200

Step 'Timeline (newest first)'
Send GET '/v1/timeline?limit=5'
Expect 200

Step 'Events seen by the tail'
$seen = @()
while ($true) {
    $line = $events.ReadLineAsync()
    if (-not $line.Wait(2000)) { break }
    if ($null -eq $line.Result) { break }
    if ($line.Result.StartsWith('event:')) { $seen += $line.Result; Write-Output "  $($line.Result)" }
    if ($line.Result -eq 'event: task.changed') { break }
}
$events.Dispose()
if ($seen -notcontains 'event: task.changed') { throw 'no task.changed event arrived' }

Step 'End the session (learned becomes a memory, next an open task)'
Send POST "/v1/sessions/$($script:session)/end" '{"summary":"Ran the curl demo","learned":["The /v1 API mirrors the MCP tools"],"next":["Try the interactive docs at /docs"]}'
Expect 200

Write-Output "`ncurl demo done: every step answered as expected."
