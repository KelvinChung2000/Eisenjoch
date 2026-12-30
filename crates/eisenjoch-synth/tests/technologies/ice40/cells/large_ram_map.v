module \$large_ram (
	input CLK, EN,
	input [3:0] WE,
	input [13:0] ADDR,
	input [15:0] WD,
	output [15:0] RD
);
	SB_SPRAM256KA _TECHMAP_REPLACE_ (
		.CLOCK(CLK), .CHIPSELECT(EN), .WREN(|WE), .MASKWREN(WE),
		.ADDRESS(ADDR), .DATAIN(WD), .DATAOUT(RD),
		.STANDBY(1'b0), .SLEEP(1'b0), .POWEROFF(1'b1)
	);
endmodule
