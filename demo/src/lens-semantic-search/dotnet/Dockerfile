# SPDX-License-Identifier: Apache-2.0
FROM mcr.microsoft.com/dotnet/sdk:10.0@sha256:4ea6fe75dd36706bb6d8c3c293d4c4315840f5d76ea28ac97def77e3ec487fa5
ENV DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
WORKDIR /app
COPY LensDemo.csproj dependencies.lock ./
COPY tests/LensDemo.Tests.csproj tests/dependencies.lock ./tests/
RUN dotnet restore tests/LensDemo.Tests.csproj --locked-mode -nodeReuse:false -p:UseSharedCompilation=false
COPY Program.cs Scoring.cs ./
COPY tests/ScoringTests.cs ./tests/
RUN dotnet build tests/LensDemo.Tests.csproj -c Release -warnaserror --no-restore -nodeReuse:false -p:UseSharedCompilation=false && dotnet build-server shutdown
ENTRYPOINT ["dotnet", "/app/bin/Release/net10.0/LensDemo.dll"]
