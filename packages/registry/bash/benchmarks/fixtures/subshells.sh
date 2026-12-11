parent=$BASHPID
for ((i = 0; i < 16; i++)); do
    ( [[ $BASHPID != "$parent" ]] ) || exit 1
done
printf '16 subshells passed\n'
