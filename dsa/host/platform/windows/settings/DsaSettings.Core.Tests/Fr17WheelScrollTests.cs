using Dsa.Settings.Core;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>FR-17: the settings pages scroll by the wheel message's delta, so a precision
/// touchpad moves smoothly, and a viewer at its end leaves the message to the one around it.</summary>
public class Fr17WheelScrollTests
{
    [Fact]
    public void fr17_a_mouse_wheel_notch_moves_three_lines_down()
    {
        Assert.Equal(48, WheelScroll.Apply(0, 1000, -WheelScroll.NotchDelta), 6);
    }

    [Fact]
    public void fr17_a_mouse_wheel_notch_up_moves_three_lines_up()
    {
        Assert.Equal(52, WheelScroll.Apply(100, 1000, WheelScroll.NotchDelta), 6);
    }

    [Fact]
    public void fr17_a_touchpad_message_moves_in_proportion_to_its_delta()
    {
        var small = 100 - WheelScroll.Apply(100, 1000, 12);
        var large = 100 - WheelScroll.Apply(100, 1000, 60);
        Assert.Equal(4.8, small, 6);
        Assert.Equal(5 * small, large, 6);
    }

    [Fact]
    public void fr17_the_offset_stays_inside_the_content()
    {
        Assert.Equal(0, WheelScroll.Apply(10, 1000, 120));
        Assert.Equal(1000, WheelScroll.Apply(990, 1000, -120));
        Assert.Equal(0, WheelScroll.Apply(0, -5, -120));
    }

    [Fact]
    public void fr17_a_viewer_with_nothing_to_scroll_does_not_take_the_wheel()
    {
        Assert.False(WheelScroll.CanMove(0, 0, 120));
        Assert.False(WheelScroll.CanMove(0, 0, -120));
        Assert.False(WheelScroll.CanMove(0, 100, 0));
    }

    [Fact]
    public void fr17_an_inner_viewer_at_its_top_passes_the_wheel_up_to_the_outer_one()
    {
        Assert.False(WheelScroll.CanMove(0, 100, 120));
        Assert.True(WheelScroll.CanMove(0, 100, -120));
    }

    [Fact]
    public void fr17_an_inner_viewer_at_its_bottom_passes_the_wheel_down_to_the_outer_one()
    {
        Assert.False(WheelScroll.CanMove(100, 100, -120));
        Assert.True(WheelScroll.CanMove(100, 100, 120));
    }

    [Fact]
    public void fr17_a_viewer_in_the_middle_takes_the_wheel_both_ways()
    {
        Assert.True(WheelScroll.CanMove(50, 100, 120));
        Assert.True(WheelScroll.CanMove(50, 100, -120));
    }
}
