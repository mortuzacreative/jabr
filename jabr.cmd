@echo off
rem Runs the Jabr interpreter: jabr run examples\hello.jabr
set "PYTHONPATH=%~dp0;%PYTHONPATH%"
python -m jabr %*
