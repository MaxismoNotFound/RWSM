# cmake -DFROM=<cargo's release folder> -DTO=<the programs' folder> -P copy-winui.cmake
# The parts of WinUI that build.rs puts next to RwsmManager.exe: its libraries, their resources and texts.
file(GLOB files "${FROM}/*.dll" "${FROM}/*.pri")
file(GLOB texts RELATIVE "${FROM}" "${FROM}/*/*.mui")
if(NOT files OR NOT texts)
    message(FATAL_ERROR "WinUI's files are not in ${FROM}")
endif()
file(COPY ${files} "${FROM}/Microsoft.UI.Xaml" DESTINATION "${TO}")
foreach(text ${texts})
    get_filename_component(language "${text}" DIRECTORY)
    file(COPY "${FROM}/${text}" DESTINATION "${TO}/${language}")
endforeach()
