BEGIN { bin = "?" }
/AST-RUN / { bin = $2; gsub(/\r/, "", bin) }
/MINI_CHROMIUM_TEST name=/ {
    line = $0; sub(/MINI_CHROMIUM_TEST name=/, "", line)
    name = line; sub(/ status=.*/, "", name)
    rest = line; sub(/^[^ ]* status=/, "", rest)
    status = rest; sub(/ .*/, "", status); gsub(/\r/, "", status)
    detail = rest; sub(/^[^ ]* /, "", detail); sub(/^detail=/, "", detail)
    if (detail == status) detail = ""
    gsub(/\r/, "", detail)
    printf "%s\t%s\t%s\t%s\t%s\n", group, bin, name, status, detail
}
/MINI_CHROMIUM_RESULT/ {
    line = $0; gsub(/\r/, "", line)
    printf "%s\t%s\tRESULT\t%s\t\n", group, bin, line
}
