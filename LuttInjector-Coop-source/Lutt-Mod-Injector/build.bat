@echo off
REM Requires the .NET 8 SDK (only on the machine that BUILDS the exe):
REM https://dotnet.microsoft.com/download/dotnet/8.0
dotnet publish LuttInjector.csproj -c Release -o dist
echo.
echo Built: dist\LuttInjector.exe  (standalone - copy it anywhere, no .NET needed)
pause
