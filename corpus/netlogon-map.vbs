' Drive mapping for the logon script; kept in VBScript for policy reasons.
Option Explicit
Dim net, server, share, letter, i
Set net = CreateObject("WScript.Network")
server = net.ComputerName
For i = 0 To 3
    Select Case i
        Case 0: letter = "P:": share = "\\%LOGONSERVER%\dfs-public"
        Case 1: letter = "H:": share = "\\%LOGONSERVER%\dfs-profiles"
        Case 2: letter = "S:": share = "\\%LOGONSERVER%\dfs-departments"
        Case 3: letter = "A:": share = "\\%LOGONSERVER%\dfs-archive"
    End Select
    On Error Resume Next
    net.MapNetworkDrive letter, share, False
    If Err.Number <> 0 Then WScript.Echo "mapping " & letter & " failed"
    On Error Goto 0
Next
