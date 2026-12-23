# SPDX-License-Identifier: Apache-2.0
FROM mcr.microsoft.com/dotnet/sdk:10.0@sha256:4ea6fe75dd36706bb6d8c3c293d4c4315840f5d76ea28ac97def77e3ec487fa5
WORKDIR /app
COPY . .
RUN dotnet restore TimeSliceEvidence.csproj --locked-mode -nodeReuse:false -p:UseSharedCompilation=false \
    && dotnet publish TimeSliceEvidence.csproj -c Release -o /out --no-restore -warnaserror -nodeReuse:false -p:UseSharedCompilation=false \
    && dotnet build-server shutdown
ENTRYPOINT ["dotnet", "/out/TimeSliceEvidence.dll"]
